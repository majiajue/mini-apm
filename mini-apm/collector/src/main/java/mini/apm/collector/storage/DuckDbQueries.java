package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ArrayNode;
import com.fasterxml.jackson.databind.node.JsonNodeFactory;
import com.fasterxml.jackson.databind.node.ObjectNode;
import mini.apm.collector.storage.TelemetryStore.MetricQuery;
import mini.apm.collector.storage.TelemetryStore.MetricSnapshots;
import mini.apm.collector.storage.TelemetryStore.ProcessList;
import mini.apm.collector.storage.TelemetryStore.RootInfo;
import mini.apm.collector.storage.TelemetryStore.ServiceInfo;
import mini.apm.collector.storage.TelemetryStore.TraceDetail;
import mini.apm.collector.storage.TelemetryStore.TraceList;
import mini.apm.collector.storage.TelemetryStore.TraceQuery;
import mini.apm.collector.storage.TelemetryStore.TraceSummary;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;

final class DuckDbQueries {

    private DuckDbQueries() {
    }

    static TraceList traces(Connection connection, TraceQuery filter) throws IOException {
        int limit = Math.max(1, Math.min(filter.limit(), 500));
        Cursor cursor = decodeCursor(filter.cursor());
        StringBuilder sql = new StringBuilder("""
                WITH root_candidates AS (
                  SELECT t.*, (SELECT s.parent_id FROM spans s WHERE s.trace_id=t.trace_id
                    AND s.service=t.service AND s.instance=t.instance AND s.span_id=t.root_span_id) parent_id
                  FROM traces t
                ), ranked_roots AS (
                  SELECT *, ROW_NUMBER() OVER (PARTITION BY trace_id ORDER BY
                    CASE WHEN parent_id IS NULL OR parent_id='' THEN 0 ELSE 1 END,
                    start_micros,service,instance,root_span_id) rn
                  FROM root_candidates
                ), trace_stats AS (
                  SELECT t.trace_id, COUNT(DISTINCT t.service) service_count,
                    (SELECT COUNT(*) FROM spans s WHERE s.trace_id=t.trace_id) span_count,
                    (SELECT MAX(CASE WHEN s.error THEN 1 ELSE 0 END)
                      FROM spans s WHERE s.trace_id=t.trace_id) has_error
                  FROM traces t GROUP BY t.trace_id
                )
                SELECT r.trace_id,r.service,r.instance,r.root_name,r.start_micros,r.duration_micros,
                  r.root_span_id,st.service_count,st.span_count,st.has_error
                FROM ranked_roots r JOIN trace_stats st ON st.trace_id=r.trace_id
                WHERE r.rn=1
                """);
        List<Object> params = new ArrayList<>();
        condition(sql, params, " AND r.service=?", filter.service());
        condition(sql, params, " AND r.duration_micros>=?", filter.minDurationMicros());
        condition(sql, params, " AND r.duration_micros<=?", filter.maxDurationMicros());
        condition(sql, params, " AND r.start_micros>=?", filter.fromMicros());
        condition(sql, params, " AND r.start_micros<=?", filter.toMicros());
        condition(sql, params, " AND r.trace_id=?", filter.traceId());
        if (filter.error() != null) {
            condition(sql, params, " AND st.has_error=?", filter.error() ? 1 : 0);
        }
        if (filter.participantService() != null) {
            StringBuilder exists = new StringBuilder(" AND EXISTS (SELECT 1 FROM spans ps WHERE ps.trace_id=r.trace_id AND ps.service=?");
            params.add(filter.participantService());
            if (filter.participantInstance() != null) {
                exists.append(" AND ps.instance=?");
                params.add(filter.participantInstance());
            }
            exists.append(')');
            sql.append(exists);
        }
        if (filter.q() != null && !filter.q().isBlank()) {
            sql.append(" AND (POSITION(LOWER(?) IN LOWER(r.root_name))>0 OR r.trace_id=?)");
            params.add(filter.q());
            params.add(filter.q());
        }
        if (cursor != null) {
            sql.append(" AND (r.start_micros<? OR (r.start_micros=? AND r.trace_id<?))");
            params.add(cursor.startMicros());
            params.add(cursor.startMicros());
            params.add(cursor.traceId());
        }
        sql.append(" ORDER BY r.start_micros DESC,r.trace_id DESC LIMIT ?");
        params.add(limit + 1);

        List<TraceSummary> traces = new ArrayList<>();
        try (PreparedStatement statement = connection.prepareStatement(sql.toString())) {
            bind(statement, params);
            try (ResultSet rs = statement.executeQuery()) {
                while (rs.next()) {
                    traces.add(new TraceSummary(rs.getString(1), rs.getString(2), rs.getString(3),
                            rs.getString(4), rs.getLong(5), rs.getLong(6), rs.getInt(10) != 0,
                            rs.getInt(9), rs.getString(7), rs.getInt(8)));
                }
            }
        } catch (SQLException e) {
            throw new StorageException("trace list query failed", e);
        }
        boolean hasMore = traces.size() > limit;
        if (hasMore) {
            traces.remove(limit);
        }
        String nextCursor = null;
        if (hasMore && !traces.isEmpty()) {
            TraceSummary last = traces.get(traces.size() - 1);
            nextCursor = encodeCursor(last.startMicros(), last.traceId());
        }
        return new TraceList(traces, nextCursor, hasMore);
    }

    static TraceDetail trace(Connection connection, String traceId) throws IOException {
        String displayService;
        try (PreparedStatement statement = connection.prepareStatement("""
                SELECT service FROM (
                  SELECT t.service,t.start_micros,t.instance,t.root_span_id,
                    (SELECT s.parent_id FROM spans s WHERE s.trace_id=t.trace_id
                      AND s.service=t.service AND s.instance=t.instance AND s.span_id=t.root_span_id) parent_id
                  FROM traces t WHERE t.trace_id=?
                ) roots
                ORDER BY CASE WHEN parent_id IS NULL OR parent_id='' THEN 0 ELSE 1 END,
                  start_micros,service,instance,root_span_id LIMIT 1
                """)) {
            statement.setString(1, traceId);
            try (ResultSet rs = statement.executeQuery()) {
                if (!rs.next()) {
                    return null;
                }
                displayService = rs.getString(1);
            }
        } catch (SQLException e) {
            throw new StorageException("trace root query failed", e);
        }

        List<JsonNode> spans = new ArrayList<>();
        long start = Long.MAX_VALUE;
        long end = Long.MIN_VALUE;
        boolean error = false;
        try (PreparedStatement statement = connection.prepareStatement("""
                SELECT service,instance,span_id,parent_id,kind,component,name,start_micros,
                  duration_micros,error,tags_json FROM spans WHERE trace_id=?
                ORDER BY start_micros,service,instance,span_id
                """)) {
            statement.setString(1, traceId);
            try (ResultSet rs = statement.executeQuery()) {
                while (rs.next()) {
                    ObjectNode span = JsonNodeFactory.instance.objectNode();
                    span.put("spanId", rs.getString(3));
                    String parent = rs.getString(4);
                    if (parent == null) {
                        span.putNull("parentId");
                    } else {
                        span.put("parentId", parent);
                    }
                    span.put("kind", rs.getString(5));
                    span.put("component", rs.getString(6));
                    span.put("name", rs.getString(7));
                    span.put("startMicros", rs.getLong(8));
                    span.put("durationMicros", rs.getLong(9));
                    span.put("error", rs.getBoolean(10));
                    span.set("tags", JsonSupport.parse(rs.getString(11)));
                    span.put("service", rs.getString(1));
                    span.put("instance", rs.getString(2));
                    spans.add(span);
                    start = Math.min(start, rs.getLong(8));
                    end = Math.max(end, rs.getLong(8) + rs.getLong(9));
                    error |= rs.getBoolean(10);
                }
            }
        } catch (SQLException | IOException e) {
            throw new StorageException("trace detail query failed", e);
        }
        List<ServiceInfo> services = services(connection, traceId);
        List<RootInfo> roots = roots(connection, traceId);
        return new TraceDetail(traceId, displayService, spans, services, roots,
                spans.isEmpty() ? 0 : start, spans.isEmpty() ? 0 : Math.max(0, end - start), error);
    }

    private static List<ServiceInfo> services(Connection connection, String traceId) throws IOException {
        List<ServiceInfo> services = new ArrayList<>();
        try (PreparedStatement statement = connection.prepareStatement("""
                SELECT DISTINCT s.service,s.instance,COALESCE(p.language,'unknown') FROM spans s
                LEFT JOIN processes p ON p.service=s.service AND p.instance=s.instance
                WHERE s.trace_id=? ORDER BY s.service,s.instance
                """)) {
            statement.setString(1, traceId);
            try (ResultSet rs = statement.executeQuery()) {
                while (rs.next()) {
                    services.add(new ServiceInfo(rs.getString(1), rs.getString(2), rs.getString(3)));
                }
            }
            return services;
        } catch (SQLException e) {
            throw new StorageException("trace services query failed", e);
        }
    }

    private static List<RootInfo> roots(Connection connection, String traceId) throws IOException {
        List<RootInfo> roots = new ArrayList<>();
        try (PreparedStatement statement = connection.prepareStatement(
                "SELECT service,instance,root_span_id FROM traces WHERE trace_id=? ORDER BY service,instance,root_span_id")) {
            statement.setString(1, traceId);
            try (ResultSet rs = statement.executeQuery()) {
                while (rs.next()) {
                    roots.add(new RootInfo(rs.getString(1), rs.getString(2), rs.getString(3)));
                }
            }
            return roots;
        } catch (SQLException e) {
            throw new StorageException("trace roots query failed", e);
        }
    }

    static MetricSnapshots metrics(Connection connection, MetricQuery filter) throws IOException {
        int limit = Math.max(0, Math.min(filter.limit(), 20_000));
        StringBuilder sql = new StringBuilder("""
                WITH selected AS (
                    SELECT service,instance,COALESCE(language,'') AS snapshot_language,timestamp_ms
                    FROM metrics WHERE service=?
                """);
        List<Object> params = new ArrayList<>();
        params.add(filter.service());
        condition(sql, params, " AND instance=?", filter.instance());
        condition(sql, params, " AND timestamp_ms>=?", filter.fromMs());
        condition(sql, params, " AND timestamp_ms<=?", filter.toMs());
        sql.append("""
                     GROUP BY service,instance,snapshot_language,timestamp_ms
                     ORDER BY timestamp_ms DESC,instance,snapshot_language LIMIT ?
                )
                SELECT s.service,s.instance,s.snapshot_language,s.timestamp_ms,
                       m.metric_name,m.metric_type,m.value,m.labels_json
                FROM selected s JOIN metrics m ON m.service=s.service AND m.instance=s.instance
                    AND m.timestamp_ms=s.timestamp_ms AND COALESCE(m.language,'')=s.snapshot_language
                ORDER BY s.timestamp_ms DESC,s.instance,s.snapshot_language,m.metric_name,m.labels_hash
                """);
        params.add(limit + 1);
        List<JsonNode> snapshots = new ArrayList<>();
        boolean truncated = false;
        try (PreparedStatement statement = connection.prepareStatement(sql.toString())) {
            bind(statement, params);
            try (ResultSet rs = statement.executeQuery()) {
                MetricKey current = null;
                ArrayNode points = null;
                while (rs.next()) {
                    MetricKey key = new MetricKey(rs.getString(1), rs.getString(2), rs.getString(3), rs.getLong(4));
                    if (!key.equals(current)) {
                        if (snapshots.size() == limit) {
                            truncated = true;
                            break;
                        }
                        current = key;
                        ObjectNode snapshot = JsonNodeFactory.instance.objectNode();
                        snapshot.put("service", key.service);
                        snapshot.put("instance", key.instance);
                        if (!key.language.isEmpty()) {
                            snapshot.put("language", key.language);
                        }
                        snapshot.put("timestamp", key.timestamp);
                        points = snapshot.putArray("metrics");
                        snapshots.add(snapshot);
                    }
                    ObjectNode metric = points.addObject();
                    metric.put("name", rs.getString(5));
                    metric.put("type", rs.getString(6));
                    metric.put("value", rs.getDouble(7));
                    metric.set("labels", JsonSupport.parse(rs.getString(8)));
                }
            }
        } catch (SQLException | IOException e) {
            throw new StorageException("metric query failed", e);
        }
        java.util.Collections.reverse(snapshots);
        return new MetricSnapshots(filter.service(), snapshots, truncated);
    }

    static ProcessList processes(Connection connection) throws IOException {
        List<JsonNode> processes = new ArrayList<>();
        try (PreparedStatement statement = connection.prepareStatement(
                "SELECT payload_json,last_seen_ms FROM processes ORDER BY service,instance");
             ResultSet rs = statement.executeQuery()) {
            while (rs.next()) {
                JsonNode payload = JsonSupport.parse(rs.getString(1));
                if (payload.isObject()) {
                    ((ObjectNode) payload).put("lastSeen", rs.getLong(2));
                }
                processes.add(payload);
            }
            return new ProcessList(processes);
        } catch (SQLException | IOException e) {
            throw new StorageException("process query failed", e);
        }
    }

    private static String encodeCursor(long startMicros, String traceId) {
        ObjectNode cursor = JsonNodeFactory.instance.objectNode();
        cursor.put("startMicros", startMicros);
        cursor.put("traceId", traceId);
        return "c1_" + Base64.getUrlEncoder().withoutPadding()
                .encodeToString(cursor.toString().getBytes(StandardCharsets.UTF_8));
    }

    private static Cursor decodeCursor(String value) {
        if (value == null || value.isBlank()) {
            return null;
        }
        try {
            if (!value.startsWith("c1_")) {
                throw new IllegalArgumentException("invalid cursor");
            }
            String json = new String(Base64.getUrlDecoder().decode(value.substring(3)), StandardCharsets.UTF_8);
            JsonNode node = JsonSupport.parse(json);
            if (!node.path("startMicros").canConvertToLong() || !node.path("traceId").isTextual()) {
                throw new IllegalArgumentException("invalid cursor");
            }
            return new Cursor(node.get("startMicros").longValue(), node.get("traceId").textValue());
        } catch (IOException | IllegalArgumentException e) {
            throw new IllegalArgumentException("invalid cursor");
        }
    }

    private static void condition(StringBuilder sql, List<Object> params, String fragment, Object value) {
        if (value != null) {
            sql.append(fragment);
            params.add(value);
        }
    }

    private static void bind(PreparedStatement statement, List<Object> params) throws SQLException {
        for (int i = 0; i < params.size(); i++) {
            statement.setObject(i + 1, params.get(i));
        }
    }

    private record Cursor(long startMicros, String traceId) {
    }

    private record MetricKey(String service, String instance, String language, long timestamp) {
    }
}
