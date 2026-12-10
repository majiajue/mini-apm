package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;

import java.io.IOException;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import static mini.apm.collector.storage.DuckDbStore.nullableLong;
import static mini.apm.collector.storage.DuckDbStore.nullableText;
import static mini.apm.collector.storage.DuckDbStore.rootSpan;
import static mini.apm.collector.storage.DuckDbStore.traceError;

/** Set-based telemetry writes over Quack. Caller owns the transaction for all tables and chunks. */
final class QuackBatch {
    private static final int MAX_SQL_CHARS = 256 * 1024;
    private static final int MAX_ROWS = 1000;
    private static final String[] PROCESS_COLUMNS =
            "service,instance,language,pid,host,runtime,started_at_ms,last_seen_ms,payload_json".split(",");
    private static final String[] SEEN_COLUMNS = {"service", "instance", "last_seen_ms"};

    private final Connection conn;
    private final long now = System.currentTimeMillis();
    private final Rows traces = new Rows("traces",
            "trace_id,service,instance,root_span_id,root_name,start_micros,duration_micros,error,span_count,ingested_at_ms",
            "trace_id,service,instance,root_span_id", "ingested_at_ms", null);
    private final Rows spans = new Rows("spans",
            "trace_id,service,instance,root_span_id,span_id,parent_id,kind,component,name,start_micros,duration_micros,error,tags_json",
            "trace_id,service,instance,span_id", "", "tags_json");
    private final Rows metrics = new Rows("metrics",
            "service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,labels_hash",
            "service,instance,timestamp_ms,metric_name,labels_hash", "", "labels_json");
    private final Rows events = new Rows("events",
            "event_id,service,instance,timestamp_ms,event_type,message,payload_json",
            "event_id", "", "payload_json");
    private final Map<List<String>, String> registrations = new LinkedHashMap<>();
    private final Map<List<String>, Object[]> seen = new LinkedHashMap<>();
    private int registrationChars;

    QuackBatch(Connection conn) {
        this.conn = conn;
    }

    void add(TelemetryType type, JsonNode node) throws SQLException {
        String service = node.get("service").textValue();
        String instance = node.get("instance").textValue();
        List<String> process = List.of(service, instance);
        seen.put(process, new Object[]{service, instance, now});
        switch (type) {
            case TRACES -> {
                String traceId = node.get("traceId").textValue();
                String rootId = node.get("rootSpanId").textValue();
                JsonNode root = rootSpan(node);
                JsonNode children = node.get("spans");
                traces.add(traceId, service, instance, rootId, root.get("name").textValue(),
                        root.get("startMicros").longValue(), root.get("durationMicros").longValue(),
                        traceError(children), children.size(), now);
                for (JsonNode span : children) {
                    spans.add(traceId, service, instance, rootId, span.get("spanId").textValue(),
                            nullableText(span, "parentId"), span.get("kind").textValue(), span.get("component").textValue(),
                            span.get("name").textValue(), span.get("startMicros").longValue(),
                            span.get("durationMicros").longValue(), span.path("error").asBoolean(false),
                            JsonSupport.canonical(span.get("tags")));
                }
            }
            case METRICS -> {
                String language = nullableText(node, "language");
                long timestamp = node.get("timestamp").longValue();
                for (JsonNode metric : node.get("metrics")) {
                    String labels = JsonSupport.canonical(metric.get("labels"));
                    metrics.add(service, instance, language, timestamp, metric.get("name").textValue(),
                            metric.get("type").textValue(), metric.get("value").doubleValue(),
                            labels, JsonSupport.sha256(labels));
                }
            }
            case EVENTS -> {
                String payload = JsonSupport.canonical(node);
                events.add(JsonSupport.sha256(payload), service, instance, node.get("timestamp").longValue(),
                        node.get("type").textValue(), nullableText(node, "message"), payload);
            }
            case PROCESSES -> {
                String registration = tuple(new Object[]{service, instance, nullableText(node, "language"),
                        nullableLong(node, "pid"), nullableText(node, "host"), nullableText(node, "runtime"),
                        nullableLong(node, "startedAt"), now, node.toString()}, PROCESS_COLUMNS);
                if (!registrations.isEmpty() && (registrationChars + registration.length() > MAX_SQL_CHARS
                        || registrations.size() == MAX_ROWS)) flushProcesses();
                String previous = registrations.put(process, registration);
                registrationChars += registration.length() + 1;
                if (previous != null) registrationChars -= previous.length() + 1;
            }
        }
    }

    void flush() throws SQLException {
        traces.flush();
        spans.flush();
        metrics.flush();
        events.flush();
        flushProcesses();
        // UPDATE only existing registrations, as in the embedded writer.
        List<String> tuples = new ArrayList<>();
        int chars = 0;
        for (Object[] row : seen.values()) {
            String tuple = tuple(row, SEEN_COLUMNS);
            if (!tuples.isEmpty() && (chars + tuple.length() > MAX_SQL_CHARS || tuples.size() == MAX_ROWS)) {
                touch(tuples);
                tuples.clear();
                chars = 0;
            }
            tuples.add(tuple);
            chars += tuple.length() + 1;
        }
        if (!tuples.isEmpty()) touch(tuples);
    }

    private void flushProcesses() throws SQLException {
        if (registrations.isEmpty()) return;
        QuackJdbc.execute(conn, "INSERT INTO processes (" + String.join(",", PROCESS_COLUMNS) + ") VALUES "
                + String.join(",", registrations.values()) + """
                 ON CONFLICT (service,instance) DO UPDATE SET language=excluded.language,pid=excluded.pid,
                   host=excluded.host,runtime=excluded.runtime,started_at_ms=excluded.started_at_ms,
                   last_seen_ms=excluded.last_seen_ms,payload_json=excluded.payload_json
                """);
        registrations.clear();
        registrationChars = 0;
    }

    private void touch(List<String> tuples) throws SQLException {
        QuackJdbc.execute(conn, "UPDATE processes p SET last_seen_ms=s.last_seen_ms FROM (VALUES "
                + String.join(",", tuples) + ") s(service,instance,last_seen_ms)"
                + " WHERE p.service=s.service AND p.instance=s.instance");
    }

    private static String tuple(Object[] values, String[] columns) throws SQLException {
        List<String> expressions = new ArrayList<>(values.length);
        for (int i = 0; i < values.length; i++) {
            String column = columns[i];
            if (values[i] != null) {
                expressions.add(QuackJdbc.expression(values[i]));
            } else {
                expressions.add(column.equals("pid") || column.equals("started_at_ms") ? "NULL::BIGINT" : "NULL::VARCHAR");
            }
        }
        return "(" + String.join(",", expressions) + ")";
    }

    private final class Rows {
        private final String table;
        private final String[] columns;
        private final List<Integer> keys;
        private final String join;
        private final String differs;
        private final String jsonColumn;
        private final Map<List<Object>, Object[]> unique = new LinkedHashMap<>();
        private final List<String> tuples = new ArrayList<>();
        private int chars;

        Rows(String table, String columns, String keys, String ignored, String jsonColumn) {
            this.table = table;
            this.columns = columns.split(",");
            List<String> keyNames = List.of(keys.split(","));
            this.keys = keyNames.stream().map(List.of(this.columns)::indexOf).toList();
            this.join = String.join(" AND ", keyNames.stream().map(c -> "t." + c + "=s." + c).toList());
            this.differs = String.join(" OR ", Arrays.stream(this.columns)
                    .filter(c -> !keyNames.contains(c) && !c.equals(ignored) && !c.equals(jsonColumn))
                    .map(c -> c.equals("value")
                            ? "(t.value IS DISTINCT FROM s.value OR signbit(t.value) IS DISTINCT FROM signbit(s.value))"
                            : "t." + c + " IS DISTINCT FROM s." + c).toList());
            this.jsonColumn = jsonColumn;
        }

        void add(Object... row) throws SQLException {
            String sql = tuple(row, columns);
            if (!tuples.isEmpty() && (chars + sql.length() > MAX_SQL_CHARS || tuples.size() == MAX_ROWS)) flush();
            List<Object> key = keys.stream().map(i -> row[i]).toList();
            Object[] previous = unique.putIfAbsent(key, row);
            if (previous != null) {
                if (!Arrays.equals(previous, row)) throw conflict();
                return;
            }
            tuples.add(sql);
            chars += sql.length() + 1;
        }

        void flush() throws SQLException {
            if (tuples.isEmpty()) return;
            String names = String.join(",", columns);
            String incoming = "WITH s(" + names + ") AS (VALUES " + String.join(",", tuples) + ") ";
            String differentFields = differs.isEmpty() ? "false" : differs;
            String flags = jsonColumn == null ? "" : ",t." + jsonColumn + ",s." + jsonColumn;
            String rowDiff = jsonColumn == null ? differentFields
                    : "(" + differentFields + ") OR t." + jsonColumn + " IS DISTINCT FROM s." + jsonColumn;
            try (var statement = conn.createStatement();
                 var result = statement.executeQuery(incoming + "SELECT (" + differentFields + ")" + flags
                         + " FROM " + table + " t JOIN s ON " + join + " WHERE " + rowDiff)) {
                while (result.next()) {
                    if (result.getBoolean(1) || jsonColumn != null
                            && !JsonSupport.parse(result.getString(2)).equals(JsonSupport.parse(result.getString(3)))) {
                        throw conflict();
                    }
                }
            } catch (IOException e) {
                throw new SQLException("Invalid stored JSON in " + table, e);
            }
            // Let the primary key reject a concurrent conflicting insert. Retrying the client batch rechecks it.
            QuackJdbc.execute(conn, "INSERT INTO " + table + " (" + names + ") " + incoming
                    + "SELECT s.* FROM s WHERE NOT EXISTS (SELECT 1 FROM " + table + " t WHERE " + join + ")");
            tuples.clear();
            unique.clear();
            chars = 0;
        }

        private SQLException conflict() {
            return new SQLException("conflicting " + table + " content");
        }
    }
}
