package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ArrayNode;
import com.fasterxml.jackson.databind.node.JsonNodeFactory;
import com.fasterxml.jackson.databind.node.ObjectNode;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * 商用级 APM 聚合查询引擎（基于 DuckDB OLAP 能力）：
 * 提供 RED 黄金指标总览、服务健康度与 Apdex、热门/慢接口 Top N、慢 SQL、异常聚合、全局依赖拓扑及存储健康统计。
 */
public final class DuckDbAnalytics {

    private static final double APDEX_T_MICROS = 500_000.0; // 500ms 满意阈值
    private static final long SLOW_THRESHOLD_MICROS = 800_000L; // 800ms 慢请求阈值

    private DuckDbAnalytics() {
    }

    public static ObjectNode overview(Connection conn, long fromMs, long toMs, String service) throws IOException {
        long fromMicros = fromMs * 1000L;
        long toMicros = toMs * 1000L;
        ObjectNode root = JsonNodeFactory.instance.objectNode();
        root.put("fromMs", fromMs);
        root.put("toMs", toMs);
        if (service != null && !service.isBlank()) {
            root.put("service", service);
        }

        try {
            root.set("kpi", queryKpi(conn, fromMicros, toMicros, fromMs, service));
            root.set("timeseries", queryTimeseries(conn, fromMicros, toMicros, service));
            root.set("services", queryServiceStats(conn, fromMicros, toMicros, service));
            root.set("endpoints", queryTopEndpoints(conn, fromMicros, toMicros, service));
            root.set("slowSql", querySlowSql(conn, fromMicros, toMicros, service));
            root.set("topErrors", queryTopErrors(conn, fromMicros, toMicros, service));
            return root;
        } catch (SQLException e) {
            throw new StorageException("overview analytics query failed", e);
        }
    }

    private static ObjectNode queryKpi(Connection conn, long fromMicros, long toMicros,
                                       long fromMs, String service) throws SQLException {
        ObjectNode kpi = JsonNodeFactory.instance.objectNode();
        StringBuilder sql = new StringBuilder("""
                SELECT COUNT(*) AS reqs,
                       SUM(CASE WHEN error THEN 1 ELSE 0 END) AS errs,
                       SUM(CASE WHEN duration_micros >= ? THEN 1 ELSE 0 END) AS slows,
                       AVG(duration_micros) / 1000.0 AS avg_ms,
                       QUANTILE_CONT(duration_micros, 0.50) / 1000.0 AS p50_ms,
                       QUANTILE_CONT(duration_micros, 0.95) / 1000.0 AS p95_ms,
                       QUANTILE_CONT(duration_micros, 0.99) / 1000.0 AS p99_ms,
                       SUM(CASE WHEN NOT error AND duration_micros <= ? THEN 1 ELSE 0 END) AS sat,
                       SUM(CASE WHEN NOT error AND duration_micros > ? AND duration_micros <= ? THEN 1 ELSE 0 END) AS tol,
                       COUNT(DISTINCT service) AS active_services
                FROM traces
                WHERE start_micros >= ? AND start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add(SLOW_THRESHOLD_MICROS);
        params.add((long) APDEX_T_MICROS);
        params.add((long) APDEX_T_MICROS);
        params.add((long) (APDEX_T_MICROS * 4));
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND service = ?");
            params.add(service);
        }
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                if (rs.next()) {
                    long reqs = rs.getLong(1);
                    long errs = rs.getLong(2);
                    long slows = rs.getLong(3);
                    double avgMs = rs.getDouble(4);
                    double p50Ms = rs.getDouble(5);
                    double p95Ms = rs.getDouble(6);
                    double p99Ms = rs.getDouble(7);
                    long sat = rs.getLong(8);
                    long tol = rs.getLong(9);
                    int activeServices = rs.getInt(10);
                    double errorRate = reqs > 0 ? (errs * 100.0 / reqs) : 0.0;
                    double apdex = reqs > 0 ? ((sat + tol * 0.5) / reqs) : 1.0;
                    double spanMinutes = Math.max(1.0 / 60.0, (toMicros - fromMicros) / 60_000_000.0);
                    kpi.put("requests", reqs);
                    kpi.put("rpm", round2(reqs / spanMinutes));
                    kpi.put("errors", errs);
                    kpi.put("errorRate", round2(errorRate));
                    kpi.put("slowRequests", slows);
                    kpi.put("avgMs", reqs > 0 ? round2(avgMs) : 0.0);
                    kpi.put("p50Ms", reqs > 0 ? round2(p50Ms) : 0.0);
                    kpi.put("p95Ms", reqs > 0 ? round2(p95Ms) : 0.0);
                    kpi.put("p99Ms", reqs > 0 ? round2(p99Ms) : 0.0);
                    kpi.put("apdex", round2(apdex));
                    kpi.put("activeServices", activeServices);
                }
            }
        }
        // 统计活跃实例数（最近窗口内上报过任意数据的进程）
        StringBuilder procSql = new StringBuilder("SELECT COUNT(*) FROM processes WHERE last_seen_ms >= ?");
        List<Object> procParams = new ArrayList<>();
        procParams.add(Math.max(0L, fromMs));
        if (service != null && !service.isBlank()) {
            procSql.append(" AND service = ?");
            procParams.add(service);
        }
        try (PreparedStatement ps = conn.prepareStatement(procSql.toString())) {
            bind(ps, procParams);
            try (ResultSet rs = ps.executeQuery()) {
                kpi.put("activeInstances", rs.next() ? rs.getInt(1) : 0);
            }
        }
        return kpi;
    }

    private static ArrayNode queryTimeseries(Connection conn, long fromMicros, long toMicros,
                                             String service) throws SQLException {
        long spanMs = Math.max(60_000L, (toMicros - fromMicros) / 1000L);
        long bucketMs;
        if (spanMs <= 20 * 60_000L) {
            bucketMs = 30_000L; // 30s 桶
        } else if (spanMs <= 2 * 3600_000L) {
            bucketMs = 60_000L; // 1m 桶
        } else if (spanMs <= 12 * 3600_000L) {
            bucketMs = 5 * 60_000L; // 5m 桶
        } else {
            bucketMs = 15 * 60_000L; // 15m 桶
        }
        long bucketMicros = bucketMs * 1000L;

        StringBuilder sql = new StringBuilder("""
                SELECT CAST(FLOOR(start_micros / ?) * ? AS BIGINT) AS bucket_micros,
                       COUNT(*) AS reqs,
                       SUM(CASE WHEN error THEN 1 ELSE 0 END) AS errs,
                       AVG(duration_micros) / 1000.0 AS avg_ms,
                       QUANTILE_CONT(duration_micros, 0.95) / 1000.0 AS p95_ms,
                       QUANTILE_CONT(duration_micros, 0.99) / 1000.0 AS p99_ms
                FROM traces
                WHERE start_micros >= ? AND start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add(bucketMicros);
        params.add(bucketMicros);
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND service = ?");
            params.add(service);
        }
        sql.append(" GROUP BY bucket_micros ORDER BY bucket_micros ASC");

        ArrayNode arr = JsonNodeFactory.instance.arrayNode();
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode pt = JsonNodeFactory.instance.objectNode();
                    long reqs = rs.getLong(2);
                    long errs = rs.getLong(3);
                    pt.put("timestamp", rs.getLong(1) / 1000L);
                    pt.put("requests", reqs);
                    pt.put("errors", errs);
                    pt.put("errorRate", reqs > 0 ? round2(errs * 100.0 / reqs) : 0.0);
                    pt.put("avgMs", round2(rs.getDouble(4)));
                    pt.put("p95Ms", round2(rs.getDouble(5)));
                    pt.put("p99Ms", round2(rs.getDouble(6)));
                    arr.add(pt);
                }
            }
        }
        return arr;
    }

    private static ArrayNode queryServiceStats(Connection conn, long fromMicros, long toMicros,
                                               String service) throws SQLException {
        StringBuilder sql = new StringBuilder("""
                SELECT t.service,
                       COALESCE(MAX(p.language), 'unknown') AS language,
                       COUNT(DISTINCT t.instance) AS instances,
                       COUNT(*) AS reqs,
                       SUM(CASE WHEN t.error THEN 1 ELSE 0 END) AS errs,
                       AVG(t.duration_micros) / 1000.0 AS avg_ms,
                       QUANTILE_CONT(t.duration_micros, 0.95) / 1000.0 AS p95_ms,
                       QUANTILE_CONT(t.duration_micros, 0.99) / 1000.0 AS p99_ms,
                       SUM(CASE WHEN NOT t.error AND t.duration_micros <= ? THEN 1 ELSE 0 END) AS sat,
                       SUM(CASE WHEN NOT t.error AND t.duration_micros > ? AND t.duration_micros <= ? THEN 1 ELSE 0 END) AS tol
                FROM traces t
                LEFT JOIN processes p ON p.service = t.service AND p.instance = t.instance
                WHERE t.start_micros >= ? AND t.start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add((long) APDEX_T_MICROS);
        params.add((long) APDEX_T_MICROS);
        params.add((long) (APDEX_T_MICROS * 4));
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND t.service = ?");
            params.add(service);
        }
        sql.append(" GROUP BY t.service ORDER BY errs DESC, reqs DESC");

        ArrayNode arr = JsonNodeFactory.instance.arrayNode();
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode item = JsonNodeFactory.instance.objectNode();
                    long reqs = rs.getLong(4);
                    long errs = rs.getLong(5);
                    long sat = rs.getLong(9);
                    long tol = rs.getLong(10);
                    item.put("service", rs.getString(1));
                    item.put("language", rs.getString(2));
                    item.put("instances", rs.getInt(3));
                    item.put("requests", reqs);
                    item.put("errors", errs);
                    item.put("errorRate", reqs > 0 ? round2(errs * 100.0 / reqs) : 0.0);
                    item.put("avgMs", round2(rs.getDouble(6)));
                    item.put("p95Ms", round2(rs.getDouble(7)));
                    item.put("p99Ms", round2(rs.getDouble(8)));
                    item.put("apdex", reqs > 0 ? round2((sat + tol * 0.5) / reqs) : 1.0);
                    arr.add(item);
                }
            }
        }
        return arr;
    }

    private static ArrayNode queryTopEndpoints(Connection conn, long fromMicros, long toMicros,
                                               String service) throws SQLException {
        StringBuilder sql = new StringBuilder("""
                SELECT service, root_name,
                       COUNT(*) AS reqs,
                       SUM(CASE WHEN error THEN 1 ELSE 0 END) AS errs,
                       AVG(duration_micros) / 1000.0 AS avg_ms,
                       QUANTILE_CONT(duration_micros, 0.95) / 1000.0 AS p95_ms,
                       MAX(duration_micros) / 1000.0 AS max_ms
                FROM traces
                WHERE start_micros >= ? AND start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND service = ?");
            params.add(service);
        }
        sql.append(" GROUP BY service, root_name ORDER BY p95_ms DESC, reqs DESC LIMIT 12");

        ArrayNode arr = JsonNodeFactory.instance.arrayNode();
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode item = JsonNodeFactory.instance.objectNode();
                    long reqs = rs.getLong(3);
                    long errs = rs.getLong(4);
                    item.put("service", rs.getString(1));
                    item.put("endpoint", rs.getString(2));
                    item.put("requests", reqs);
                    item.put("errors", errs);
                    item.put("errorRate", reqs > 0 ? round2(errs * 100.0 / reqs) : 0.0);
                    item.put("avgMs", round2(rs.getDouble(5)));
                    item.put("p95Ms", round2(rs.getDouble(6)));
                    item.put("maxMs", round2(rs.getDouble(7)));
                    arr.add(item);
                }
            }
        }
        return arr;
    }

    private static ArrayNode querySlowSql(Connection conn, long fromMicros, long toMicros,
                                          String service) throws SQLException {
        StringBuilder sql = new StringBuilder("""
                SELECT service, name,
                       COUNT(*) AS calls,
                       SUM(CASE WHEN error THEN 1 ELSE 0 END) AS errs,
                       AVG(duration_micros) / 1000.0 AS avg_ms,
                       MAX(duration_micros) / 1000.0 AS max_ms,
                       ARG_MAX(trace_id, duration_micros) AS slowest_trace_id
                FROM spans
                WHERE component = 'jdbc' AND start_micros >= ? AND start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND service = ?");
            params.add(service);
        }
        sql.append(" GROUP BY service, name ORDER BY avg_ms DESC, calls DESC LIMIT 12");

        ArrayNode arr = JsonNodeFactory.instance.arrayNode();
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode item = JsonNodeFactory.instance.objectNode();
                    item.put("service", rs.getString(1));
                    item.put("sql", rs.getString(2));
                    item.put("calls", rs.getLong(3));
                    item.put("errors", rs.getLong(4));
                    item.put("avgMs", round2(rs.getDouble(5)));
                    item.put("maxMs", round2(rs.getDouble(6)));
                    item.put("sampleTraceId", rs.getString(7));
                    arr.add(item);
                }
            }
        }
        return arr;
    }

    private static ArrayNode queryTopErrors(Connection conn, long fromMicros, long toMicros,
                                            String service) throws SQLException {
        StringBuilder sql = new StringBuilder("""
                SELECT service, name, component,
                       COUNT(*) AS count,
                       MAX(start_micros) AS last_micros,
                       ARG_MAX(trace_id, start_micros) AS sample_trace_id,
                       ARG_MAX(tags_json, start_micros) AS sample_tags
                FROM spans
                WHERE error = TRUE AND start_micros >= ? AND start_micros <= ?
                """);
        List<Object> params = new ArrayList<>();
        params.add(fromMicros);
        params.add(toMicros);
        if (service != null && !service.isBlank()) {
            sql.append(" AND service = ?");
            params.add(service);
        }
        sql.append(" GROUP BY service, name, component ORDER BY count DESC, last_micros DESC LIMIT 15");

        ArrayNode arr = JsonNodeFactory.instance.arrayNode();
        try (PreparedStatement ps = conn.prepareStatement(sql.toString())) {
            bind(ps, params);
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode item = JsonNodeFactory.instance.objectNode();
                    item.put("service", rs.getString(1));
                    item.put("name", rs.getString(2));
                    item.put("component", rs.getString(3));
                    item.put("count", rs.getLong(4));
                    item.put("lastSeenMs", rs.getLong(5) / 1000L);
                    item.put("sampleTraceId", rs.getString(6));
                    String errMsg = extractErrorMessage(rs.getString(7));
                    item.put("message", errMsg);
                    arr.add(item);
                }
            }
        }
        return arr;
    }

    private static String extractErrorMessage(String tagsJson) {
        if (tagsJson == null || tagsJson.isBlank()) {
            return "error=true";
        }
        try {
            JsonNode tags = JsonSupport.parse(tagsJson);
            if (tags.has("error") && !tags.get("error").isNull()) {
                String msg = tags.get("error").asText();
                int nl = msg.indexOf('\n');
                return nl > 0 ? msg.substring(0, nl) : msg;
            }
            if (tags.has("http.status_code")) {
                return "HTTP " + tags.get("http.status_code").asText();
            }
        } catch (Exception ignored) {
        }
        return "error=true";
    }

    /**
     * 全局服务依赖拓扑图：
     * 1) 通过跨服务 span 的 parent_id 关联统计服务到服务调用边；
     * 2) 通过 component='jdbc' 统计服务到数据库节点的调用边。
     */
    public static ObjectNode topology(Connection conn, long fromMs, long toMs) throws IOException {
        long fromMicros = fromMs * 1000L;
        long toMicros = toMs * 1000L;
        ObjectNode root = JsonNodeFactory.instance.objectNode();
        root.put("fromMs", fromMs);
        root.put("toMs", toMs);

        Map<String, ObjectNode> nodeMap = new LinkedHashMap<>();
        ArrayNode edges = JsonNodeFactory.instance.arrayNode();

        try {
            // 1. 所有活跃服务节点（合并 traces 统计与 processes 语言）
            try (PreparedStatement ps = conn.prepareStatement("""
                    SELECT t.service,
                           COALESCE(MAX(p.language), 'unknown') AS lang,
                           COUNT(*) AS reqs,
                           SUM(CASE WHEN t.error THEN 1 ELSE 0 END) AS errs,
                           AVG(t.duration_micros) / 1000.0 AS avg_ms,
                           QUANTILE_CONT(t.duration_micros, 0.95) / 1000.0 AS p95_ms
                    FROM traces t
                    LEFT JOIN processes p ON p.service = t.service AND p.instance = t.instance
                    WHERE t.start_micros >= ? AND t.start_micros <= ?
                    GROUP BY t.service
                    ORDER BY reqs DESC
                    """)) {
                ps.setLong(1, fromMicros);
                ps.setLong(2, toMicros);
                try (ResultSet rs = ps.executeQuery()) {
                    while (rs.next()) {
                        String svc = rs.getString(1);
                        ObjectNode n = JsonNodeFactory.instance.objectNode();
                        long reqs = rs.getLong(3);
                        long errs = rs.getLong(4);
                        n.put("id", svc);
                        n.put("name", svc);
                        n.put("type", "service");
                        n.put("language", rs.getString(2));
                        n.put("requests", reqs);
                        n.put("errors", errs);
                        n.put("errorRate", reqs > 0 ? round2(errs * 100.0 / reqs) : 0.0);
                        n.put("avgMs", round2(rs.getDouble(5)));
                        n.put("p95Ms", round2(rs.getDouble(6)));
                        nodeMap.put(svc, n);
                    }
                }
            }

            // 2. 跨服务调用边：child.parent_id = parent.span_id AND child.service != parent.service
            try (PreparedStatement ps = conn.prepareStatement("""
                    SELECT p.service AS src, c.service AS dst,
                           COUNT(*) AS calls,
                           SUM(CASE WHEN c.error OR p.error THEN 1 ELSE 0 END) AS errs,
                           AVG(p.duration_micros) / 1000.0 AS avg_ms,
                           QUANTILE_CONT(p.duration_micros, 0.95) / 1000.0 AS p95_ms
                    FROM spans c
                    JOIN spans p ON c.trace_id = p.trace_id AND c.parent_id = p.span_id
                    WHERE c.service != p.service
                      AND c.start_micros >= ? AND c.start_micros <= ?
                    GROUP BY p.service, c.service
                    ORDER BY calls DESC
                    """)) {
                ps.setLong(1, fromMicros);
                ps.setLong(2, toMicros);
                try (ResultSet rs = ps.executeQuery()) {
                    while (rs.next()) {
                        String src = rs.getString(1);
                        String dst = rs.getString(2);
                        long calls = rs.getLong(3);
                        long errs = rs.getLong(4);
                        ensureNode(nodeMap, src, "service", "unknown");
                        ensureNode(nodeMap, dst, "service", "unknown");
                        ObjectNode e = JsonNodeFactory.instance.objectNode();
                        e.put("source", src);
                        e.put("target", dst);
                        e.put("protocol", "HTTP");
                        e.put("calls", calls);
                        e.put("errors", errs);
                        e.put("errorRate", calls > 0 ? round2(errs * 100.0 / calls) : 0.0);
                        e.put("avgMs", round2(rs.getDouble(5)));
                        e.put("p95Ms", round2(rs.getDouble(6)));
                        edges.add(e);
                    }
                }
            }

            // 3. 数据库调用边：component = 'jdbc'
            try (PreparedStatement ps = conn.prepareStatement("""
                    SELECT service,
                           COUNT(*) AS calls,
                           SUM(CASE WHEN error THEN 1 ELSE 0 END) AS errs,
                           AVG(duration_micros) / 1000.0 AS avg_ms,
                           QUANTILE_CONT(duration_micros, 0.95) / 1000.0 AS p95_ms
                    FROM spans
                    WHERE component = 'jdbc'
                      AND start_micros >= ? AND start_micros <= ?
                    GROUP BY service
                    """)) {
                ps.setLong(1, fromMicros);
                ps.setLong(2, toMicros);
                try (ResultSet rs = ps.executeQuery()) {
                    while (rs.next()) {
                        String src = rs.getString(1);
                        String dbId = "db:" + src + "-h2";
                        long calls = rs.getLong(2);
                        long errs = rs.getLong(3);
                        ensureNode(nodeMap, src, "service", "java");
                        ObjectNode dbNode = JsonNodeFactory.instance.objectNode();
                        dbNode.put("id", dbId);
                        dbNode.put("name", src + " DB");
                        dbNode.put("type", "database");
                        dbNode.put("language", "SQL/JDBC");
                        dbNode.put("requests", calls);
                        dbNode.put("errors", errs);
                        dbNode.put("errorRate", calls > 0 ? round2(errs * 100.0 / calls) : 0.0);
                        dbNode.put("avgMs", round2(rs.getDouble(4)));
                        dbNode.put("p95Ms", round2(rs.getDouble(5)));
                        nodeMap.put(dbId, dbNode);

                        ObjectNode e = JsonNodeFactory.instance.objectNode();
                        e.put("source", src);
                        e.put("target", dbId);
                        e.put("protocol", "JDBC");
                        e.put("calls", calls);
                        e.put("errors", errs);
                        e.put("errorRate", calls > 0 ? round2(errs * 100.0 / calls) : 0.0);
                        e.put("avgMs", round2(rs.getDouble(4)));
                        e.put("p95Ms", round2(rs.getDouble(5)));
                        edges.add(e);
                    }
                }
            }
        } catch (SQLException e) {
            throw new StorageException("topology query failed", e);
        }

        ArrayNode nodes = JsonNodeFactory.instance.arrayNode();
        nodeMap.values().forEach(nodes::add);
        root.set("nodes", nodes);
        root.set("edges", edges);
        return root;
    }

    private static void ensureNode(Map<String, ObjectNode> map, String id, String type, String lang) {
        if (!map.containsKey(id)) {
            ObjectNode n = JsonNodeFactory.instance.objectNode();
            n.put("id", id);
            n.put("name", id);
            n.put("type", type);
            n.put("language", lang);
            n.put("requests", 0);
            n.put("errors", 0);
            n.put("errorRate", 0.0);
            n.put("avgMs", 0.0);
            n.put("p95Ms", 0.0);
            map.put(id, n);
        }
    }

    public static ObjectNode storageStats(Connection conn, Path dbFile, int queueDepth,
                                          long totalWrites, long failedWrites, long startedAtMs) throws IOException {
        ObjectNode root = JsonNodeFactory.instance.objectNode();
        root.put("engine", "DuckDB");
        if (dbFile == null) {
            root.put("file", "remote");
            root.putNull("fileSizeBytes");
        } else {
            root.put("file", dbFile.getFileName().toString());
            try {
                root.put("fileSizeBytes", Files.exists(dbFile) ? Files.size(dbFile) : 0L);
            } catch (IOException e) {
                root.put("fileSizeBytes", 0L);
            }
        }
        root.put("queueDepth", queueDepth);
        root.put("totalWrites", totalWrites);
        root.put("failedWrites", failedWrites);
        root.put("uptimeMs", Math.max(0L, System.currentTimeMillis() - startedAtMs));

        ObjectNode counts = root.putObject("counts");
        Map<String, String> tables = new HashMap<>();
        tables.put("traces", "SELECT COUNT(*) FROM traces");
        tables.put("spans", "SELECT COUNT(*) FROM spans");
        tables.put("metrics", "SELECT COUNT(*) FROM metrics");
        tables.put("events", "SELECT COUNT(*) FROM events");
        tables.put("processes", "SELECT COUNT(*) FROM processes");
        tables.put("alertRules", "SELECT COUNT(*) FROM alert_rules");
        tables.put("alertEvents", "SELECT COUNT(*) FROM alert_events");
        try {
            for (Map.Entry<String, String> entry : tables.entrySet()) {
                try (PreparedStatement ps = conn.prepareStatement(entry.getValue());
                     ResultSet rs = ps.executeQuery()) {
                    counts.put(entry.getKey(), rs.next() ? rs.getLong(1) : 0L);
                }
            }
        } catch (SQLException e) {
            throw new StorageException("storage stats query failed", e);
        }
        return root;
    }

    private static void bind(PreparedStatement ps, List<Object> params) throws SQLException {
        for (int i = 0; i < params.size(); i++) {
            ps.setObject(i + 1, params.get(i));
        }
    }

    private static double round2(double v) {
        if (!Double.isFinite(v)) {
            return 0.0;
        }
        return Math.round(v * 100.0) / 100.0;
    }
}
