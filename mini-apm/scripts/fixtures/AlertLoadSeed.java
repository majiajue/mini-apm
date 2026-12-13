import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

/** One million samples in a new disposable database, refreshed on each benchmark run. */
class AlertLoadSeed {
    public static void main(String[] args) throws Exception {
        if (args.length != 3 || Files.exists(Path.of(args[0]))) {
            throw new IllegalArgumentException("Usage: AlertLoadSeed NEW_DATABASE SCHEMA_SQL ENABLED");
        }
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[0]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=2");
            sql.execute("SET memory_limit='384MB'");
            sql.execute(Files.readString(Path.of(args[1])));
            sql.execute("ALTER TABLE alert_rules ADD COLUMN IF NOT EXISTS instance VARCHAR");
            long now = System.currentTimeMillis();
            for (int start = 0; start < 100; start += 5) {
                sql.execute("""
                    INSERT INTO otlp_metric_points
                    SELECT 'infra.mysql','db-'||n,'unknown',ms,ms*1000000,'mysql.threads','sum',mod(t,30),
                      json_object('kind',kind),kind,'{"unit":"1","aggregationTemporality":"cumulative","monotonic":false}'
                    FROM range(%d,%d) a(n), (SELECT i AS t,%d-i*30000 AS ms FROM range(2500) b(i)),
                      (VALUES ('running'),('connected'),('created'),('cached')) c(kind)
                    """.formatted(start, start+5, now));
            }
            sql.execute("""
                INSERT INTO alert_rules
                (id,name,service,instance,metric,threshold,window_minutes,operator,severity,enabled,created_at_ms,updated_at_ms)
                SELECT 'db-'||n,'peak','infra.mysql','db-'||n,'db_mysql_connected',27,1440,'>','warning',%b,%d,%d
                FROM range(100) a(n)
                """.formatted(Boolean.parseBoolean(args[2]), now, now));
            sql.execute("CHECKPOINT");
        }
    }
}
