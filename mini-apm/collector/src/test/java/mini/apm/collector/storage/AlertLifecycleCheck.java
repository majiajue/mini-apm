package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

/** Standalone regression for v1 upgrades, missing data and incidents spanning evaluation windows. */
public final class AlertLifecycleCheck {
    private static final ObjectMapper JSON = new ObjectMapper();

    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("mini-apm-alert-check");
        Path file = dir.resolve("test.duckdb");
        try {
            try (DuckDbStore init = new DuckDbStore(file)) {
                check(init.getAlerts(10).get("rules").size() == 3, "default rules");
            }
            try (var conn = DriverManager.getConnection("jdbc:duckdb:" + file);
                 var sql = conn.createStatement()) {
                sql.execute("UPDATE schema_meta SET schema_version=1");
                sql.execute("ALTER TABLE alert_events DROP COLUMN closed_at_ms");
                sql.execute("ALTER TABLE alert_events DROP COLUMN window_minutes");
                sql.execute("""
                        INSERT INTO alert_events VALUES
                        ('old','rule-jvm-deadlock','deadlock','orders','deadlock_threads',1,0,'critical','firing','',1000,NULL),
                        ('kept','rule-jvm-deadlock','deadlock','orders','deadlock_threads',2,0,'critical','acknowledged','',2000,2100),
                        ('orphan','removed','errors','stock','error_count',3,2,'warning','firing','',3000,NULL)
                        """);
            }
            try (DuckDbStore store = new DuckDbStore(file)) {
                check(store.getAlerts(10,"closed",null).get("events").size() == 2, "legacy duplicates and removed rules");
                store.evaluateAlerts();
                check(store.getAlerts(10,"acknowledged",null).get("events").size() == 1, "hold when data is missing");
                long now = System.currentTimeMillis();
                ObjectNode sample = (ObjectNode) JSON.readTree("""
                        {"service":"orders","instance":"jvm-1","metrics":[
                        {"name":"jvm.threads.deadlocked","labels":{},"type":"gauge","value":2}]}
                        """);
                sample.put("timestamp", now);
                store.add(TelemetryType.METRICS, sample);
                check(store.evaluateAlerts() == 0, "continued incident was re-triggered after a window");
                check(store.ackAlertEvent("kept"), "ack retry");
                JsonNode open = store.getAlerts(10,"acknowledged",null).get("events").get(0);
                check(open.get("ackedAtMs").asLong() == 2100, "ack timestamp changed");
                store.deleteAlertRule("rule-jvm-deadlock");
                store.deleteAlertRule("rule-error-rate");
                store.deleteAlertRule("rule-p99-slow");
            }
            try (DuckDbStore reopened = new DuckDbStore(file)) {
                JsonNode alerts = reopened.getAlerts(10);
                check(alerts.get("rules").isEmpty(), "deleted rules were seeded again");
                check(alerts.get("events").size() == 3 && alerts.get("firingCount").asLong() == 0, "restart state");
                for (JsonNode event : alerts.get("events")) {
                    check("closed".equals(event.get("status").asText()) && event.get("closedAtMs").isNumber(), "administrative closure");
                }
            }
            System.out.println("ALERT LIFECYCLE PASS");
        } finally {
            Files.deleteIfExists(file);
            Files.deleteIfExists(dir);
        }
    }
}
