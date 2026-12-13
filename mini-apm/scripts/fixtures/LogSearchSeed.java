import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

// Closed, synthetic database. Each request owns one Span and one in four also emits an ERROR.
class LogSearchSeed {
    public static void main(String[] args) throws Exception {
        if ((args.length != 2 && args.length != 3) || Files.exists(Path.of(args[0]))) {
            throw new IllegalArgumentException("Usage: LogSearchSeed NEW_DATABASE SCHEMA_SQL [HOURS]");
        }
        int hours = args.length == 3 ? Integer.parseInt(args[2]) : 1;
        if (hours < 1 || hours > 10) throw new IllegalArgumentException("Expected 1 to 10 hours");
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[0]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=4");
            sql.execute(hours == 1 ? "SET memory_limit='1024MB'" : "SET memory_limit='5120MB'");
            sql.execute(Files.readString(Path.of(args[1])));
            // Each bounded chunk covers one hour. Retain ten rows per timestamp.
            for (int hour = 0; hour < hours; hour++) {
                sql.execute("""
                    CREATE TEMP TABLE ids AS
                    SELECT i, lower(md5('trace-'||i)) tid, substr(md5('span-'||i),1,16) sid,
                        1700000000000+(i//10)*45 t,
                        CASE WHEN i%%3=0 THEN 'stock' ELSE 'orders' END svc,
                        'app-'||(i%%17) inst, '/api/orders/'||(i%%997) url
                    FROM range(%d,%d) f(i)
                    """.formatted(hour * 800000, (hour + 1) * 800000));
                sql.execute("""
                    INSERT INTO traces
                    SELECT tid,svc,inst,sid,'GET '||url,t*1000,8000,i%4=0,1,t FROM ids
                    """);
                sql.execute("""
                    INSERT INTO spans
                    SELECT tid,svc,inst,sid,sid,NULL,'ENTRY','http-server','GET '||url,t*1000,8000,i%4=0,
                        CASE WHEN i%4=0 THEN '{"http.status_code":500}' ELSE '{"http.status_code":200}' END FROM ids
                    """);
                sql.execute("""
                    INSERT INTO request_logs SELECT tid,sid,t,'GET',url,CASE WHEN i%4=0 THEN 500 ELSE 200 END FROM ids
                    """);
                sql.execute("""
                    INSERT INTO application_errors
                    SELECT tid,sid,sha256('error-'||i),t,'demo.'||svc||'.Controller',
                        'Order processing failed for order '||i||' reason=timeout shard='||(i%37)||' request='||tid
                    FROM ids WHERE i%4=0
                    """);
                sql.execute("DROP TABLE ids");
                System.out.println("Hours generated: " + (hour + 1));
            }
            sql.execute("CHECKPOINT");
            try (var rows = sql.executeQuery("""
                SELECT (SELECT count(*) FROM request_logs), (SELECT count(*) FROM application_errors),
                       (SELECT count(*) FROM spans)
                """)) {
                if (!rows.next() || rows.getLong(1) != 800000 * hours || rows.getLong(2) != 200000 * hours || rows.getLong(3) != 800000 * hours)
                    throw new AssertionError("Unexpected seed counts");
                System.out.printf("%d access + %d errors, %d spans%n", rows.getLong(1), rows.getLong(2), rows.getLong(3));
            }
        }
    }
}
