import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

class QueryLoadSeed {
    public static void main(String[] args) throws Exception {
        if (args.length != 2 || Files.exists(Path.of(args[0]))) {
            throw new IllegalArgumentException("Usage: QueryLoadSeed NEW_DATABASE SCHEMA_SQL");
        }
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[0]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=4");
            sql.execute(Files.readString(Path.of(args[1])));
            // Equal start times exercise the cursor's Trace ID tie-breaker.
            sql.execute("""
                CREATE TEMP TABLE ids AS
                SELECT i, lpad(to_hex(i),32,'0') id, 1700000000000000+(i//3)*1000 t
                FROM range(1,150001) r(i)
                """);
            sql.execute("""
                INSERT INTO traces
                SELECT id,'orders','a','root','GET /orders',t,8000,false,7,0 FROM ids
                UNION ALL
                SELECT id,'stock','b','child','GET /stock',t-100,2000,i%7=0,1,0 FROM ids
                """);
            sql.execute("""
                INSERT INTO spans
                SELECT id, CASE WHEN j=7 THEN 'stock' ELSE 'orders' END,
                    CASE WHEN j=7 THEN 'b' ELSE 'a' END,
                    CASE WHEN j=7 THEN 'child' ELSE 'root' END,
                    CASE WHEN j=7 THEN 'child' WHEN j=0 THEN 'root' ELSE 'step'||j END,
                    CASE WHEN j=0 THEN NULL ELSE 'root' END,
                    'ENTRY','http','operation',t+j,500,j=7 AND i%7=0,'{}'
                FROM ids,range(8) s(j)
                """);
            sql.execute("""
                INSERT INTO metrics
                SELECT 'orders','a','java',1700000000000+i*10000,'gauge-'||j,'gauge',i+j,'{}','none'
                FROM range(8640) r(i),range(24) m(j)
                """);
            sql.execute("CHECKPOINT");
        }
    }
}
