import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

// One million application lines per hour. Eight correlated records and two
// background messages per group, generated in timestamp order.
class ApplicationLogSeed {
    public static void main(String[] args) throws Exception {
        boolean rich = args.length == 5 && args[4].equals("--large-vocabulary");
        if ((args.length != 3 && args.length != 4 && !rich) || Files.exists(Path.of(args[0]))) {
            throw new IllegalArgumentException("Usage: ApplicationLogSeed NEW_DATABASE SCHEMA_SQL HOURS [BILINGUAL_START_MS [--large-vocabulary]]");
        }
        int hours = Integer.parseInt(args[2]);
        if (hours < 1 || hours > 10) throw new IllegalArgumentException("Expected 1 to 10 hours");
        long start = args.length >= 4 ? Long.parseLong(args[3]) : 1700000000000L;
        String chinese = args.length >= 4 ? """
                       ||CASE WHEN j=0 THEN ' 加载订单上下文' WHEN j=1 THEN ' 缓存查询'
                            WHEN j=7 AND i%10=0 THEN ' 订单处理失败' WHEN j=6 THEN ' 库存不足'
                            WHEN j>=8 THEN ' 后台对账' ELSE ' 订单处理步骤' END
                       ||if(i%100000=0 AND j=4,' 小时切换核验','')
                """ : "";
        // 65,536 distinct Han pairs. Ten neighboring orders share a pair,
        // then the sequence repeats after 655,360 orders.
        if (rich) chinese += " ||' '||chr(19968 + ((i//2560)%256)::INT)||chr(20736 + ((i//10)%256)::INT)";
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[0]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=4");
            sql.execute("SET memory_limit='3072MB'");
            sql.execute("SET checkpoint_threshold='4GB'");
            String schema = Files.readString(Path.of(args[1]));
            // Use the managed tier layout directly to avoid re-converting each copy.
            if (rich) schema = schema.replace("event_id VARCHAR PRIMARY KEY, timestamp_ms",
                                             "event_id VARCHAR NOT NULL, timestamp_ms");
            sql.execute(schema);
            for (int hour = 0; hour < hours; hour++) {
                sql.execute("""
                    CREATE TEMP TABLE ids AS
                    SELECT i, md5('trace-'||i) tid, substr(md5('span-'||i),1,16) sid,
                        %d+i*36 t,
                        CASE WHEN i%%3=0 THEN 'stock' ELSE 'orders' END svc,
                        'app-'||(i%%17) inst
                    FROM range(%d,%d) f(i)
                    """.formatted(start, hour * 100000, (hour + 1) * 100000));
                sql.execute("""
                    INSERT INTO traces
                    SELECT tid,svc,inst,sid,'GET /orders',t*1000,32000,i%10=0,1,t FROM ids
                    """);
                sql.execute("""
                    INSERT INTO spans
                    SELECT tid,svc,inst,sid,sid,NULL,'ENTRY','http-server','GET /orders',t*1000,32000,i%10=0,
                        CASE WHEN i%10=0 THEN '{"http.status_code":500}' ELSE '{"http.status_code":200}' END FROM ids
                    """);
                sql.execute("""
                    INSERT INTO application_logs
                    SELECT sha256('app-'||i||'-'||j), t+j*3,
                        CASE WHEN j=0 THEN 'TRACE' WHEN j=1 THEN 'DEBUG'
                             WHEN j=7 AND i%10=0 THEN 'ERROR' WHEN j=6 THEN 'WARN' ELSE 'INFO' END,
                        svc,inst,'demo.'||svc||CASE WHEN j>=8 THEN '.Scheduler' ELSE '.OrderService' END,
                        CASE WHEN j=0 THEN 'Loading order context' WHEN j=1 THEN 'Cache lookup'
                             WHEN j=7 AND i%10=0 THEN 'Order processing failed' WHEN j=6 THEN 'Stock level low'
                             WHEN j>=8 THEN 'Background reconciliation' ELSE 'Order processing step' END
                        BILINGUAL
                        ||' order='||i||' stage='||j||' region='||(i%17)||' durationMs='||(i%271),
                        if(j>=8,'',tid),if(j>=8,'',sid)
                    FROM ids,range(10) s(j) ORDER BY t,j
                    """.replace("BILINGUAL", chinese));
                sql.execute("DROP TABLE ids");
                System.out.println("Hours generated: " + (hour + 1));
            }
            sql.execute("CHECKPOINT");
            try (var rows = sql.executeQuery("""
                SELECT level,count(*),countif(trace_id='') FROM application_logs GROUP BY level ORDER BY level
                """)) {
                long count = 0;
                while (rows.next()) {
                    count += rows.getLong(2);
                    System.out.printf("%s %d, unlinked %d%n",rows.getString(1), rows.getLong(2), rows.getLong(3));
                }
                if (count != 1000000L * hours) throw new AssertionError("Unexpected seed count");
            }
        }
    }
}
