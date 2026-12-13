import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

/** Closed, synthetic SQL span fixture for benchmark-database-sql.py. */
class DatabaseSqlSeed {
    public static void main(String[] args) throws Exception {
        if (args.length != 2 || Files.exists(Path.of(args[0]))) {
            throw new IllegalArgumentException("Usage: DatabaseSqlSeed NEW_DATABASE SCHEMA_SQL");
        }
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[0]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=2");
            sql.execute("SET memory_limit='256MB'");
            sql.execute(Files.readString(Path.of(args[1])));
            sql.execute("""
                INSERT INTO spans
                SELECT printf('%032x',i),'inventory','app-1','root',printf('%016x',i),NULL,'EXIT','jdbc',
                    'SELECT … FROM … WHERE … = ?',1700000000000000+i,500+i%5741,false,
                    json_object('db.system','postgresql','mini_apm.db.instance',printf('db-%d',i%4),
                                'mini.sql.fingerprint',sha256((i%10000)::varchar))
                FROM range(1,1000001) t(i)
                """);
            sql.execute("CHECKPOINT");
        }
    }
}
