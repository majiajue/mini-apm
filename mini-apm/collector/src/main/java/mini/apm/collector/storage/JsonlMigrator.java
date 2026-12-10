package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/**
 * M9-3 JSONL 只读一次性迁移工具（设计文档 11.5）。
 * 顺序读取 traces/metrics/events/processes.jsonl，幂等写入 DuckDB，记录 migration_state 断点，
 * 不修改、不删除原 JSONL 文件。
 */
public final class JsonlMigrator {

    private static final ObjectMapper MAPPER = new ObjectMapper();

    private static final List<Map.Entry<String, TelemetryType>> FILES = List.of(
            Map.entry("processes.jsonl", TelemetryType.PROCESSES),
            Map.entry("traces.jsonl", TelemetryType.TRACES),
            Map.entry("metrics.jsonl", TelemetryType.METRICS),
            Map.entry("events.jsonl", TelemetryType.EVENTS)
    );

    public record BadLine(String file, long lineNumber, String reason) {
    }

    public record FileReport(String file, long linesRead, long imported, long skipped, long failed,
                             String fingerprint, boolean alreadyCompleted) {
    }

    public record MigrationReport(List<FileReport> files, List<BadLine> badLines) {
    }

    public static void main(String[] args) throws Exception {
        Path dataDir = Path.of(args.length > 0 ? args[0] : "data");
        Path dbFile = args.length > 1 ? Path.of(args[1]) : dataDir.resolve("mini-apm.duckdb");
        MigrationReport report = migrate(dataDir, dbFile);
        System.out.println("=== mini-apm JSONL -> DuckDB Migration Report ===");
        for (FileReport fr : report.files()) {
            System.out.printf("  %-16s read=%-6d imported=%-6d skipped=%-6d failed=%-4d completed=%s sha256=%s%n",
                    fr.file(), fr.linesRead(), fr.imported(), fr.skipped(), fr.failed(),
                    fr.alreadyCompleted(), fr.fingerprint() == null ? "-" : fr.fingerprint().substring(0, 12));
        }
        if (!report.badLines().isEmpty()) {
            System.out.println("Bad lines (" + report.badLines().size() + "):");
            for (BadLine bl : report.badLines()) {
                System.out.printf("  %s:%d -> %s%n", bl.file(), bl.lineNumber(), bl.reason());
            }
        }
    }

    public static MigrationReport migrate(Path dataDir, Path dbFile) throws IOException {
        List<FileReport> reports = new ArrayList<>();
        List<BadLine> badLines = new ArrayList<>();
        try (DuckDbStore store = new DuckDbStore(dbFile)) {
            Path absDb = dbFile.toAbsolutePath();
            try (Connection stateConn = DriverManager.getConnection("jdbc:duckdb:" + absDb)) {
                for (Map.Entry<String, TelemetryType> entry : FILES) {
                    String name = entry.getKey();
                    TelemetryType type = entry.getValue();
                    Path file = dataDir.resolve(name);
                    if (!Files.exists(file)) {
                        reports.add(new FileReport(name, 0, 0, 0, 0, null, false));
                        continue;
                    }
                    reports.add(migrateFile(store, stateConn, file, name, type, badLines));
                }
            } catch (SQLException e) {
                throw new StorageException("migration state access failed", e);
            }
        }
        return new MigrationReport(reports, badLines);
    }

    private static FileReport migrateFile(DuckDbStore store, Connection stateConn,
                                          Path file, String name, TelemetryType type,
                                          List<BadLine> badLines) throws IOException, SQLException {
        String fingerprint = sha256(file);
        long resumeLine = 0;
        long prevImported = 0;
        try (PreparedStatement ps = stateConn.prepareStatement(
                "SELECT committed_offset, imported_count, completed_at_ms, source_fingerprint "
                        + "FROM migration_state WHERE source_file=?")) {
            ps.setString(1, name);
            try (ResultSet rs = ps.executeQuery()) {
                if (rs.next()) {
                    long committed = rs.getLong(1);
                    prevImported = rs.getLong(2);
                    long completedAt = rs.getLong(3);
                    boolean hasCompleted = !rs.wasNull() && completedAt > 0;
                    String oldFp = rs.getString(4);
                    if (hasCompleted && fingerprint.equals(oldFp)) {
                        return new FileReport(name, committed, 0, committed, 0, fingerprint, true);
                    }
                    if (fingerprint.equals(oldFp)) {
                        resumeLine = committed;
                    }
                }
            }
        }

        long lineNo = 0;
        long imported = 0;
        long skipped = 0;
        long failed = 0;
        List<PendingLine> pending = new ArrayList<>(250);
        try (BufferedReader reader = Files.newBufferedReader(file, StandardCharsets.UTF_8)) {
            String line;
            while ((line = reader.readLine()) != null) {
                lineNo++;
                if (lineNo <= resumeLine) {
                    skipped++;
                    continue;
                }
                if (line.isBlank()) {
                    skipped++;
                    continue;
                }
                try {
                    JsonNode node = MAPPER.readTree(line);
                    pending.add(new PendingLine(lineNo, store.enqueueAsync(type, node)));
                } catch (Exception e) {
                    failed++;
                    badLines.add(new BadLine(name, lineNo, e.getMessage() == null ? e.getClass().getSimpleName() : e.getMessage()));
                }
                if (pending.size() >= 250) {
                    long[] res = flushPending(pending, name, badLines);
                    imported += res[0];
                    failed += res[1];
                    saveState(stateConn, name, lineNo, prevImported + imported, null, fingerprint);
                }
            }
        }
        if (!pending.isEmpty()) {
            long[] res = flushPending(pending, name, badLines);
            imported += res[0];
            failed += res[1];
        }
        saveState(stateConn, name, lineNo, prevImported + imported, System.currentTimeMillis(), fingerprint);
        return new FileReport(name, lineNo, imported, skipped, failed, fingerprint, false);
    }

    private static long[] flushPending(List<PendingLine> pending, String fileName, List<BadLine> badLines) {
        long ok = 0;
        long fail = 0;
        for (PendingLine p : pending) {
            try {
                p.future.get(30, java.util.concurrent.TimeUnit.SECONDS);
                ok++;
            } catch (Exception e) {
                fail++;
                Throwable cause = e.getCause() != null ? e.getCause() : e;
                badLines.add(new BadLine(fileName, p.lineNo, cause.getMessage() == null ? cause.getClass().getSimpleName() : cause.getMessage()));
            }
        }
        pending.clear();
        return new long[]{ok, fail};
    }

    private record PendingLine(long lineNo, java.util.concurrent.CompletableFuture<Object> future) {
    }

    private static void saveState(Connection conn, String sourceFile, long committedOffset,
                                  long importedCount, Long completedAtMs, String fingerprint) throws SQLException {
        try (PreparedStatement del = conn.prepareStatement("DELETE FROM migration_state WHERE source_file=?")) {
            del.setString(1, sourceFile);
            del.executeUpdate();
        }
        try (PreparedStatement ins = conn.prepareStatement(
                "INSERT INTO migration_state (source_file, committed_offset, imported_count, completed_at_ms, source_fingerprint) "
                        + "VALUES (?,?,?,?,?)")) {
            ins.setString(1, sourceFile);
            ins.setLong(2, committedOffset);
            ins.setLong(3, importedCount);
            if (completedAtMs == null) {
                ins.setNull(4, java.sql.Types.BIGINT);
            } else {
                ins.setLong(4, completedAtMs);
            }
            ins.setString(5, fingerprint);
            ins.executeUpdate();
        }
    }

    private static String sha256(Path file) throws IOException {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            try (InputStream in = Files.newInputStream(file)) {
                byte[] buf = new byte[8192];
                int n;
                while ((n = in.read(buf)) > 0) {
                    md.update(buf, 0, n);
                }
            }
            return HexFormat.of().formatHex(md.digest());
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException(e);
        }
    }

    private JsonlMigrator() {
    }
}
