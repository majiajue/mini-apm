import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;

// Offline verification for a fresh --fixed-seconds run after the Collector exits.
// The fixture and result database are always attached read-only.
class VerifyLogMix {
    private static String quote(Path path) {
        return "'" + path.toAbsolutePath().toString().replace("'", "''") + "'";
    }

    private static List<String> hourly(Statement sql, String source, long end) throws Exception {
        var hashes = new ArrayList<String>();
        try (var rows = sql.executeQuery("""
                SELECT timestamp_ms//3600000 h, count(*),
                       bit_xor(hash(event_id,timestamp_ms,level,service,instance,logger,message,trace_id,span_id))
                FROM %s WHERE timestamp_ms < %d GROUP BY h ORDER BY h
                """.formatted(source, end))) {
            while (rows.next()) {
                if (rows.getLong(2) != 1000000) throw new AssertionError("Wrong count for hour " + rows.getLong(1));
                hashes.add(rows.getLong(1) + "/" + rows.getString(3));
            }
        }
        if (hashes.size() != 10) throw new AssertionError("Expected 10 hours");
        return hashes;
    }

    // Closed, read-only snapshots only. Free blocks can be reused by any
    // table. Separately count slots in one non-null column per row group,
    // including slots still occupied by deleted rows until compaction.
    private static void allocation(Statement sql, String catalog) throws Exception {
        try (var rows = sql.executeQuery("SELECT block_size,total_blocks,used_blocks,free_blocks "
                + "FROM pragma_database_size() WHERE database_name='" + catalog + "'")) {
            if (!rows.next()) throw new AssertionError("Missing block counts");
            System.out.printf("%s blockBytes=%d blocks=%d used=%d free=%d%n",
                    catalog, rows.getLong(1), rows.getLong(2), rows.getLong(3), rows.getLong(4));
        }
        for (String table : List.of("application_logs", "spans", "traces")) {
            String name = catalog + "." + table;
            try (var rows = sql.executeQuery("""
                    SELECT count(*),coalesce(sum(slots),0),(SELECT count(*) FROM %s)
                    FROM (SELECT row_group_id,sum(count) slots FROM pragma_storage_info('%s')
                          WHERE column_id=0 AND segment_type <> 'VALIDITY' AND persistent
                          GROUP BY row_group_id)
                    """.formatted(name, name))) {
                if (!rows.next()) throw new AssertionError("Missing row group stats");
                long slots = rows.getLong(2), visible = rows.getLong(3);
                System.out.printf("%s groups=%d slots=%d visible=%d gap=%d%n",
                        name, rows.getLong(1), slots, visible, slots - visible);
            }
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 3) throw new IllegalArgumentException("Expected FIXTURE START_MS RUN_DIR ...");
        long end = Long.parseLong(args[1]) + 10 * 3600000L;
        try (var db = DriverManager.getConnection("jdbc:duckdb:");
             var sql = db.createStatement()) {
            sql.execute("SET threads=2; SET memory_limit='256MB'");
            sql.execute("ATTACH " + quote(Path.of(args[0])) + " AS seed (READ_ONLY)");
            allocation(sql, "seed");
            var original = hourly(sql, "seed.application_logs", end);
            for (int i = 2; i < args.length; i++) {
                Path dir = Path.of(args[i]);
                Path file = dir.resolve("mini-apm.duckdb");
                if (Files.exists(Path.of(file + ".wal"))) throw new IllegalStateException("Close the writer first");
                long batches;
                try (var report = sql.executeQuery("SELECT fixed.seconds * fixed.batchesPerSecondPerStream FROM read_json_auto("
                        + quote(dir.resolve("result.json")) + ")")) {
                    if (!report.next() || (batches = report.getLong(1)) <= 0) throw new AssertionError("Missing rate");
                }
                sql.execute("ATTACH " + quote(file) + " AS live (READ_ONLY)");
                String source = "(SELECT * FROM live.application_logs UNION ALL SELECT * FROM read_parquet("
                        + quote(dir.resolve("auto/default/*.parquet")) + ",hive_partitioning=false))";
                if (!original.equals(hourly(sql, source, end))) throw new AssertionError("History changed in " + dir);
                try (var rows = sql.executeQuery("SELECT count(*),count(DISTINCT event_id) FROM live.application_logs WHERE timestamp_ms >= " + end)) {
                    if (!rows.next() || rows.getLong(1) != batches * 32 || rows.getLong(2) != batches * 32)
                        throw new AssertionError("Missing or duplicate live events");
                }
                try (var rows = sql.executeQuery("""
                        SELECT count(*),min(n),max(n) FROM (
                            SELECT trace_id,count(*) n FROM live.spans WHERE service='bench-orders' GROUP BY trace_id
                        )
                        """)) {
                    if (!rows.next() || rows.getLong(1) != batches * 4 || rows.getLong(2) != 8 || rows.getLong(3) != 8)
                        throw new AssertionError("Missing or partial traces");
                }
                allocation(sql, "live");
                sql.execute("DETACH live");
                System.out.printf("PASS %s 10 hourly counts and hashes, %d new events, %d complete traces, %d spans%n",
                        dir, batches * 32, batches * 4, batches * 32);
            }
        }
    }
}
