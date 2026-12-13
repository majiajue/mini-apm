import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;

// Make a new hot database without altering the original benchmark fixture.
class HotLogSubset {
    public static void main(String[] args) throws Exception {
        if (args.length != 4 || !Files.isRegularFile(Path.of(args[0])) || Files.exists(Path.of(args[1]))) {
            throw new IllegalArgumentException("Expected FIXTURE NEW_DATABASE SCHEMA_SQL CUTOFF_MS");
        }
        long cutoff = Long.parseLong(args[3]);
        try (var db = DriverManager.getConnection("jdbc:duckdb:" + args[1]);
             var sql = db.createStatement()) {
            sql.execute("SET threads=3");
            sql.execute("SET memory_limit='1536MB'");
            sql.execute(Files.readString(Path.of(args[2])));
            sql.execute("ATTACH '" + args[0].replace("'", "''") + "' AS seed (READ_ONLY)");
            for (var table : new String[]{"traces", "spans", "application_logs"}) {
                var where = table.equals("application_logs") ? " WHERE timestamp_ms >= " + cutoff : "";
                sql.execute("INSERT INTO " + table + " SELECT * FROM seed." + table + where);
                try (var rows = sql.executeQuery("SELECT count(*) FROM " + table)) {
                    rows.next();
                    System.out.println(table + " " + rows.getLong(1));
                }
            }
            sql.execute("CHECKPOINT");
        }
    }
}
