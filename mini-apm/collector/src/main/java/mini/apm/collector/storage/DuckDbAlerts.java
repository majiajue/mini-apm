package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ArrayNode;
import com.fasterxml.jackson.databind.node.JsonNodeFactory;
import com.fasterxml.jackson.databind.node.ObjectNode;

import java.io.IOException;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.UUID;

/**
 * 商用级告警规则与事件管理（持久化于 DuckDB alert_rules / alert_events）。
 * 支持指标：error_rate(%)、p95_ms(ms)、p99_ms(ms)、error_count(次)、deadlock_threads(线程数)。
 */
public final class DuckDbAlerts {

    private DuckDbAlerts() {
    }

    static void upgradeLifecycle(Connection conn) throws SQLException {
        try (var statement = conn.createStatement()) {
            statement.execute("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS closed_at_ms BIGINT");
            statement.execute("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS window_minutes INTEGER");
            // Legacy events were created once per window. Keep the newest open event per rule/service.
            try (var close = conn.prepareStatement("""
                    UPDATE alert_events SET status='closed', closed_at_ms=?
                    WHERE status IN ('firing','acknowledged') AND (
                        NOT EXISTS (SELECT 1 FROM alert_rules r WHERE r.id=alert_events.rule_id AND r.enabled
                            AND r.metric=alert_events.metric AND r.threshold=alert_events.threshold
                            AND (r.service='*' OR r.service=alert_events.service))
                        OR id IN (SELECT id FROM alert_events WHERE status IN ('firing','acknowledged')
                            QUALIFY row_number() OVER (PARTITION BY rule_id,service
                                ORDER BY triggered_at_ms DESC,id DESC)>1))
                    """)) {
                close.setLong(1, System.currentTimeMillis());
                close.executeUpdate();
            }
        }
    }

    public static void seedDefaultRules(Connection writeConn) throws SQLException {
        try (PreparedStatement ps = writeConn.prepareStatement("SELECT COUNT(*) FROM alert_rules");
             ResultSet rs = ps.executeQuery()) {
            if (rs.next() && rs.getLong(1) > 0) {
                return;
            }
        }
        long now = System.currentTimeMillis();
        insertRule(writeConn, "rule-error-rate", "服务错误率过高", "*", "error_rate", ">", 5.0, 5, "critical", true, now);
        insertRule(writeConn, "rule-p99-slow", "接口 P99 响应过慢", "*", "p99_ms", ">", 800.0, 5, "warning", true, now);
        insertRule(writeConn, "rule-jvm-deadlock", "JVM 检测到死锁线程", "*", "deadlock_threads", ">", 0.0, 5, "critical", true, now);
    }

    private static void insertRule(Connection conn, String id, String name, String service,
                                   String metric, String operator, double threshold,
                                   int windowMinutes, String severity, boolean enabled, long now) throws SQLException {
        try (PreparedStatement ps = conn.prepareStatement("""
                INSERT INTO alert_rules (id, name, service, metric, operator, threshold,
                  window_minutes, severity, enabled, created_at_ms, updated_at_ms)
                VALUES (?,?,?,?,?,?,?,?,?,?,?)
                """)) {
            ps.setString(1, id);
            ps.setString(2, name);
            ps.setString(3, service);
            ps.setString(4, metric);
            ps.setString(5, operator);
            ps.setDouble(6, threshold);
            ps.setInt(7, windowMinutes);
            ps.setString(8, severity);
            ps.setBoolean(9, enabled);
            ps.setLong(10, now);
            ps.setLong(11, now);
            ps.executeUpdate();
        }
    }

    public static ObjectNode listAlerts(Connection readConn, int eventLimit) throws IOException {
        return listAlerts(readConn, eventLimit, null, null);
    }

    public static ObjectNode listAlerts(Connection readConn, int eventLimit, String statusFilter, String before) throws IOException {
        if (statusFilter != null && !List.of("firing", "acknowledged", "resolved", "closed").contains(statusFilter)) {
            throw new IllegalArgumentException("unsupported alert status");
        }
        int limit = Math.max(1, Math.min(eventLimit, 500));
        ObjectNode root = JsonNodeFactory.instance.objectNode();
        ArrayNode rules = root.putArray("rules");
        ArrayNode events = root.putArray("events");
        long activeCount = 0;
        try {
            try (PreparedStatement ps = readConn.prepareStatement("""
                    SELECT id, name, service, metric, operator, threshold, window_minutes,
                           severity, enabled, created_at_ms, updated_at_ms
                    FROM alert_rules ORDER BY created_at_ms ASC
                    """);
                 ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    ObjectNode r = JsonNodeFactory.instance.objectNode();
                    r.put("id", rs.getString(1));
                    r.put("name", rs.getString(2));
                    r.put("service", rs.getString(3));
                    r.put("metric", rs.getString(4));
                    r.put("operator", rs.getString(5));
                    r.put("threshold", rs.getDouble(6));
                    r.put("windowMinutes", rs.getInt(7));
                    r.put("severity", rs.getString(8));
                    r.put("enabled", rs.getBoolean(9));
                    r.put("createdAtMs", rs.getLong(10));
                    r.put("updatedAtMs", rs.getLong(11));
                    rules.add(r);
                }
            }
            String cursorClause = before == null ? "" : """
                    AND EXISTS (SELECT 1 FROM alert_events boundary WHERE boundary.id=?
                        AND (e.triggered_at_ms,e.id) < (boundary.triggered_at_ms,boundary.id))
                    """;
            String sql = """
                    SELECT page.*, totals.firing_count FROM
                        (SELECT COUNT(*) AS firing_count FROM alert_events WHERE status='firing') totals
                    LEFT JOIN (
                        SELECT id, rule_id, rule_name, service, metric, actual_value, threshold,
                               severity, status, message, triggered_at_ms, acked_at_ms, closed_at_ms, window_minutes
                        FROM alert_events e WHERE TRUE
                    """ + (statusFilter == null ? "" : " AND e.status=? ") + cursorClause + """
                        ORDER BY triggered_at_ms DESC, id DESC LIMIT ?
                    ) page ON TRUE ORDER BY triggered_at_ms DESC, id DESC
                    """;
            root.putNull("nextCursor");
            try (PreparedStatement ps = readConn.prepareStatement(sql)) {
                int param = 1;
                if (statusFilter != null) ps.setString(param++, statusFilter);
                if (before != null) ps.setString(param++, before);
                ps.setInt(param, limit + 1);
                try (ResultSet rs = ps.executeQuery()) {
                    while (rs.next()) {
                        activeCount = rs.getLong("firing_count");
                        if (rs.getString(1) == null) break;
                        if (events.size() == limit) {
                            root.put("nextCursor", events.get(limit - 1).get("id").asText());
                            break;
                        }
                        ObjectNode e = JsonNodeFactory.instance.objectNode();
                        String status = rs.getString(9);
                        e.put("windowMinutes", (Integer) rs.getObject("window_minutes"));
                        e.put("closedAtMs", (Long) rs.getObject("closed_at_ms"));
                        e.put("id", rs.getString(1));
                        e.put("ruleId", rs.getString(2));
                        e.put("ruleName", rs.getString(3));
                        e.put("service", rs.getString(4));
                        e.put("metric", rs.getString(5));
                        e.put("actualValue", rs.getDouble(6));
                        e.put("threshold", rs.getDouble(7));
                        e.put("severity", rs.getString(8));
                        e.put("status", status);
                        e.put("message", rs.getString(10));
                        e.put("triggeredAtMs", rs.getLong(11));
                        long acked = rs.getLong(12);
                        if (!rs.wasNull() && acked > 0) {
                            e.put("ackedAtMs", acked);
                        } else {
                            e.putNull("ackedAtMs");
                        }
                        events.add(e);
                    }
                }
            }
        } catch (SQLException e) {
            throw new StorageException("alerts query failed", e);
        }
        root.put("firingCount", activeCount);
        return root;
    }

    public static String upsertRule(Connection writeConn, JsonNode body) throws SQLException {
        String name = body.path("name").asText("").trim();
        if (name.isEmpty()) {
            throw new IllegalArgumentException("rule name is required");
        }
        String service = body.path("service").asText("*").trim();
        if (service.isEmpty()) {
            service = "*";
        }
        String metric = body.path("metric").asText("").trim();
        if (!List.of("error_rate", "p95_ms", "p99_ms", "error_count", "deadlock_threads").contains(metric)) {
            throw new IllegalArgumentException("unsupported alert metric: " + metric);
        }
        String operator = body.path("operator").asText(">").trim();
        if (!List.of(">", ">=", "<", "<=").contains(operator)) {
            operator = ">";
        }
        double threshold = body.path("threshold").asDouble(Double.NaN);
        if (!Double.isFinite(threshold) || threshold < 0) {
            throw new IllegalArgumentException("threshold must be a non-negative number");
        }
        int windowMinutes = Math.max(1, Math.min(body.path("windowMinutes").asInt(5), 1440));
        String severity = body.path("severity").asText("warning").trim().toLowerCase();
        if (!List.of("critical", "warning", "info").contains(severity)) {
            severity = "warning";
        }
        boolean enabled = body.path("enabled").asBoolean(true);
        String id = body.path("id").asText("").trim();
        long now = System.currentTimeMillis();

        if (id.isEmpty()) {
            id = "rule-" + UUID.randomUUID().toString().substring(0, 8);
            insertRule(writeConn, id, name, service, metric, operator, threshold, windowMinutes, severity, enabled, now);
        } else {
            // Keep the original trigger context when a rule is repurposed.
            try (var close = writeConn.prepareStatement("""
                    UPDATE alert_events SET status='closed', closed_at_ms=?
                    WHERE rule_id=? AND status IN ('firing','acknowledged') AND EXISTS (
                        SELECT 1 FROM alert_rules WHERE id=? AND
                            (NOT ? OR service<>? OR metric<>? OR operator<>? OR threshold<>? OR window_minutes<>?))
                    """)) {
                close.setLong(1, now);
                close.setString(2, id);
                close.setString(3, id);
                close.setBoolean(4, enabled);
                close.setString(5, service);
                close.setString(6, metric);
                close.setString(7, operator);
                close.setDouble(8, threshold);
                close.setInt(9, windowMinutes);
                close.executeUpdate();
            }
            try (var update = writeConn.prepareStatement("""
                    UPDATE alert_rules SET name=?,service=?,metric=?,operator=?,threshold=?,
                        window_minutes=?,severity=?,enabled=?,updated_at_ms=? WHERE id=?
                    """)) {
                update.setString(1, name);
                update.setString(2, service);
                update.setString(3, metric);
                update.setString(4, operator);
                update.setDouble(5, threshold);
                update.setInt(6, windowMinutes);
                update.setString(7, severity);
                update.setBoolean(8, enabled);
                update.setLong(9, now);
                update.setString(10, id);
                if (update.executeUpdate() == 0) {
                    insertRule(writeConn, id, name, service, metric, operator, threshold, windowMinutes, severity, enabled, now);
                }
            }
        }
        return id;
    }

    public static boolean deleteRule(Connection writeConn, String id) throws SQLException {
        try (PreparedStatement close = writeConn.prepareStatement(
                "UPDATE alert_events SET status='closed', closed_at_ms=? WHERE rule_id=? AND status IN ('firing','acknowledged')")) {
            close.setLong(1, System.currentTimeMillis());
            close.setString(2, id);
            close.executeUpdate();
        }
        try (PreparedStatement ps = writeConn.prepareStatement("DELETE FROM alert_rules WHERE id=?")) {
            ps.setString(1, id);
            return ps.executeUpdate() > 0;
        }
    }

    public static boolean ackEvent(Connection writeConn, String eventId) throws SQLException {
        try (PreparedStatement ps = writeConn.prepareStatement(
                "UPDATE alert_events SET status='acknowledged', acked_at_ms=COALESCE(acked_at_ms,?) WHERE id=? AND status IN ('firing','acknowledged')")) {
            ps.setLong(1, System.currentTimeMillis());
            ps.setString(2, eventId);
            return ps.executeUpdate() > 0;
        }
    }

    /**
     * 评估所有启用的告警规则，写入新触发的告警事件（同一规则和服务持续异常时保留同一事件）。
     */
    public static int evaluate(Connection writeConn) throws SQLException {
        long nowMs = System.currentTimeMillis();
        List<RuleRow> rules = new ArrayList<>();
        try (PreparedStatement ps = writeConn.prepareStatement("""
                SELECT id, name, service, metric, operator, threshold, window_minutes, severity
                FROM alert_rules WHERE enabled = TRUE
                """);
             ResultSet rs = ps.executeQuery()) {
            while (rs.next()) {
                rules.add(new RuleRow(rs.getString(1), rs.getString(2), rs.getString(3),
                        rs.getString(4), rs.getString(5), rs.getDouble(6), rs.getInt(7), rs.getString(8)));
            }
        }
        int triggered = 0;
        for (RuleRow rule : rules) {
            long fromMs = nowMs - rule.windowMinutes * 60_000L;
            List<ServiceValue> values = measureMetric(writeConn, rule, fromMs, nowMs);
            Set<String> openServices = openServices(writeConn, rule.id);
            for (ServiceValue sv : values) {
                if (matches(sv.value, rule.operator, rule.threshold)) {
                    if (!openServices.contains(sv.service)) {
                        insertAlertEvent(writeConn, rule, sv.service, sv.value, nowMs);
                        triggered++;
                    }
                } else if (openServices.contains(sv.service)) {
                    try (var resolve = writeConn.prepareStatement("""
                            UPDATE alert_events SET status='resolved', closed_at_ms=?
                            WHERE rule_id=? AND service=? AND status IN ('firing','acknowledged')
                            """)) {
                        resolve.setLong(1, nowMs);
                        resolve.setString(2, rule.id);
                        resolve.setString(3, sv.service);
                        resolve.executeUpdate();
                    }
                }
            }
        }
        return triggered;
    }

    private static List<ServiceValue> measureMetric(Connection conn, RuleRow rule,
                                                    long fromMs, long toMs) throws SQLException {
        List<ServiceValue> out = new ArrayList<>();
        boolean allServices = "*".equals(rule.service);
        if ("deadlock_threads".equals(rule.metric)) {
            String sql = "SELECT service, MAX(value) FROM metrics WHERE metric_name='jvm.threads.deadlocked' "
                    + "AND timestamp_ms >= ? AND timestamp_ms <= ?"
                    + (allServices ? "" : " AND service = ?")
                    + " GROUP BY service";
            try (PreparedStatement ps = conn.prepareStatement(sql)) {
                ps.setLong(1, fromMs);
                ps.setLong(2, toMs);
                if (!allServices) {
                    ps.setString(3, rule.service);
                }
                try (ResultSet rs = ps.executeQuery()) {
                    while (rs.next()) {
                        out.add(new ServiceValue(rs.getString(1), rs.getDouble(2)));
                    }
                }
            }
            return out;
        }

        String expr = switch (rule.metric) {
            case "error_rate" -> "SUM(CASE WHEN error THEN 1 ELSE 0 END) * 100.0 / COUNT(*)";
            case "p95_ms" -> "QUANTILE_CONT(duration_micros, 0.95) / 1000.0";
            case "p99_ms" -> "QUANTILE_CONT(duration_micros, 0.99) / 1000.0";
            case "error_count" -> "SUM(CASE WHEN error THEN 1 ELSE 0 END)";
            default -> "0";
        };
        String sql = "SELECT service, " + expr + " FROM traces WHERE start_micros >= ? AND start_micros <= ?"
                + (allServices ? "" : " AND service = ?")
                + " GROUP BY service HAVING COUNT(*) > 0";
        try (PreparedStatement ps = conn.prepareStatement(sql)) {
            ps.setLong(1, fromMs * 1000L);
            ps.setLong(2, toMs * 1000L);
            if (!allServices) {
                ps.setString(3, rule.service);
            }
            try (ResultSet rs = ps.executeQuery()) {
                while (rs.next()) {
                    double v = rs.getDouble(2);
                    if (Double.isFinite(v)) {
                        out.add(new ServiceValue(rs.getString(1), v));
                    }
                }
            }
        }
        return out;
    }

    private static Set<String> openServices(Connection conn, String ruleId) throws SQLException {
        Set<String> services = new HashSet<>();
        try (var query = conn.prepareStatement(
                "SELECT service FROM alert_events WHERE rule_id=? AND status IN ('firing','acknowledged')")) {
            query.setString(1, ruleId);
            try (ResultSet rs = query.executeQuery()) {
                while (rs.next()) services.add(rs.getString(1));
            }
        }
        return services;
    }

    private static void insertAlertEvent(Connection conn, RuleRow rule, String service,
                                         double actual, long nowMs) throws SQLException {
        String unit = switch (rule.metric) {
            case "error_rate" -> "%";
            case "p95_ms", "p99_ms" -> " ms";
            case "deadlock_threads" -> " 线程";
            default -> " 次";
        };
        String msg = String.format("%s 在最近 %d 分钟内 %s = %.2f%s（阈值 %s %.2f%s）",
                service, rule.windowMinutes, rule.metric, actual, unit, rule.operator, rule.threshold, unit);
        try (PreparedStatement ps = conn.prepareStatement("""
                INSERT INTO alert_events (id, rule_id, rule_name, service, metric, actual_value,
                  threshold, severity, status, message, triggered_at_ms, acked_at_ms, window_minutes)
                VALUES (?,?,?,?,?,?,?,?,?,?,?,NULL,?)
                """)) {
            ps.setString(1, "evt-" + UUID.randomUUID().toString().substring(0, 10));
            ps.setString(2, rule.id);
            ps.setString(3, rule.name);
            ps.setString(4, service);
            ps.setString(5, rule.metric);
            ps.setDouble(6, actual);
            ps.setDouble(7, rule.threshold);
            ps.setString(8, rule.severity);
            ps.setString(9, "firing");
            ps.setString(10, msg);
            ps.setLong(11, nowMs);
            ps.setInt(12, rule.windowMinutes);
            ps.executeUpdate();
        }
    }

    private static boolean matches(double actual, String op, double threshold) {
        return switch (op) {
            case ">" -> actual > threshold;
            case ">=" -> actual >= threshold;
            case "<" -> actual < threshold;
            case "<=" -> actual <= threshold;
            default -> actual > threshold;
        };
    }

    private record RuleRow(String id, String name, String service, String metric,
                           String operator, double threshold, int windowMinutes, String severity) {
    }

    private record ServiceValue(String service, double value) {
    }
}
