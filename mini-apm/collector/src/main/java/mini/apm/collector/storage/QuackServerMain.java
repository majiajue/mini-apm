package mini.apm.collector.storage;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;

import static mini.apm.collector.storage.QuackJdbc.execute;

/** Loopback DuckDB process for an isolated Quack deployment or a benchmark. */
public final class QuackServerMain {
    private QuackServerMain() {}

    public static void main(String[] args) throws Exception {
        if (args.length < 1 || args.length > 4) {
            throw new IllegalArgumentException("usage: QuackServerMain <db-file> [port=9494] [memory-mb=256] [threads=2]");
        }
        int port = option(args, 1, 9494, 1, 65535);
        int memoryMb = option(args, 2, 256, 64, 65536);
        int threads = option(args, 3, 2, 1, 64);
        String uri = "quack:127.0.0.1:" + port;
        var config = QuackJdbc.config(uri, System.getenv("MINI_QUACK_EXTENSION_DIR"), System.getenv("MINI_QUACK_TOKEN_FILE"));
        Path file = Path.of(args[0]).toAbsolutePath();
        Files.createDirectories(file.getParent());
        Class.forName("org.duckdb.DuckDBDriver");
        Connection conn = DriverManager.getConnection("jdbc:duckdb:" + file);
        try {
            QuackJdbc.loadExtensions(conn, config.extensionDir());
            execute(conn, "SET threads=" + threads);
            execute(conn, "SET memory_limit='" + memoryMb + "MB'");
            execute(conn, "SET max_temp_directory_size='2GB'");
            try {
                execute(conn, "CALL quack_serve(" + QuackJdbc.literal(uri)
                        + ", token=" + QuackJdbc.literal(config.token()) + ")");
            } catch (SQLException e) {
                throw new SQLException("Quack server failed to bind " + uri, e.getSQLState(), e.getErrorCode());
            }
            Runtime.getRuntime().addShutdownHook(new Thread(() -> {
                try (conn) {
                    execute(conn, "CALL quack_stop(" + QuackJdbc.literal(uri) + ")");
                } catch (SQLException e) {
                    System.err.println("Quack shutdown failed");
                }
            }, "mini-apm-quack-shutdown"));
            System.out.println("Quack ready on " + uri);
            new java.util.concurrent.CountDownLatch(1).await();
        } catch (Exception e) {
            conn.close();
            throw e;
        }
    }

    private static int option(String[] args, int index, int fallback, int min, int max) {
        int value = args.length <= index ? fallback : Integer.parseInt(args[index]);
        if (value < min || value > max) throw new IllegalArgumentException("Quack server parameter out of range");
        return value;
    }
}
