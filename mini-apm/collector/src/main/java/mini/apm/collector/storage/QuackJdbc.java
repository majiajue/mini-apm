package mini.apm.collector.storage;

import java.io.IOException;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;

/** Narrow JDBC bridge for the statements used by the store. Quack 2.0.1 does not bind JDBC parameters. */
final class QuackJdbc implements AutoCloseable {
    record Config(String uri, Path extensionDir, String token) {
        Config {
            if (uri == null || !uri.matches("quack:(?://)?[A-Za-z0-9.-]+:[0-9]{1,5}")) {
                throw new IllegalArgumentException("MINI_QUACK_URI must be quack:host:port");
            }
            if (token == null || !token.matches("[A-Za-z0-9_-]{24,128}")) {
                throw new IllegalArgumentException("Quack token file must contain 24–128 URL-safe characters");
            }
        }

        @Override public String toString() {
            return "Quack configuration for " + uri;
        }
    }

    private final Config config;
    private final Connection connection;
    private Connection delegate;
    private volatile int connections;
    private boolean manual;
    private boolean transaction;
    private boolean closed;

    QuackJdbc(Config config) {
        this.config = config;
        connection = (Connection) Proxy.newProxyInstance(Connection.class.getClassLoader(),
                new Class<?>[]{Connection.class}, (proxy, method, args) -> switch (method.getName()) {
                    case "createStatement" -> statement();
                    case "prepareStatement" -> prepare((String) args[0]);
                    case "setAutoCommit" -> {
                        if (transaction) finish("COMMIT");
                        manual = !((Boolean) args[0]);
                        yield null;
                    }
                    case "getAutoCommit" -> !manual;
                    case "commit" -> { finish("COMMIT"); yield null; }
                    case "rollback" -> { finish("ROLLBACK"); yield null; }
                    case "isClosed" -> closed;
                    case "close" -> { close(); yield null; }
                    default -> throw new SQLFeatureNotSupportedException("Quack JDBC connection: " + method.getName());
                });
    }

    Connection connection() { return connection; }
    int connections() { return connections; }

    void connect() throws SQLException {
        if (closed) throw new SQLException("Quack session is closed");
        if (delegate != null) return;
        Connection opened = DriverManager.getConnection("jdbc:duckdb:");
        try {
            loadExtensions(opened, config.extensionDir());
            execute(opened, "SET threads=1");
            execute(opened, "SET memory_limit='64MB'");
            execute(opened, "SET http_timeout=2");
            execute(opened, "SET http_retries=0");
            try {
                execute(opened, "ATTACH " + literal(config.uri()) + " AS apm_remote (TOKEN " + literal(config.token()) + ")");
            } catch (SQLException e) {
                // The driver can echo the ATTACH statement and token.
                throw new SQLException("Quack attach failed", e.getSQLState(), e.getErrorCode());
            }
            execute(opened, "CONNECT apm_remote");
            delegate = opened;
            connections++;
        } catch (SQLException | RuntimeException e) {
            try { opened.close(); } catch (SQLException ignored) {}
            throw e;
        }
    }

    static Config config(String uri, String directory, String tokenFile) throws IOException {
        if (directory == null || directory.isBlank() || tokenFile == null || tokenFile.isBlank()) {
            throw new IllegalArgumentException("MINI_QUACK_EXTENSION_DIR and MINI_QUACK_TOKEN_FILE are required");
        }
        Path file = Path.of(tokenFile);
        if (Files.size(file) > 256) throw new IllegalArgumentException("Quack token file is too large");
        return new Config(uri, Path.of(directory).toAbsolutePath(), Files.readString(file).strip());
    }

    static void loadExtensions(Connection conn, Path directory) throws SQLException {
        for (String extension : List.of("httpfs", "quack")) {
            execute(conn, "LOAD " + literal(directory.resolve(extension + ".duckdb_extension").toString()));
        }
    }

    private Statement statement() throws SQLException {
        connect();
        if (manual && !transaction) {
            execute(delegate, "BEGIN TRANSACTION");
            transaction = true;
        }
        return delegate.createStatement();
    }

    private void finish(String sql) throws SQLException {
        if (transaction) {
            execute(delegate, sql);
            transaction = false;
        }
    }

    void reset() {
        Connection previous = delegate;
        delegate = null;
        transaction = false;
        if (previous != null) {
            try { previous.close(); } catch (SQLException ignored) {}
        }
    }

    @Override public void close() {
        closed = true;
        reset();
    }

    private PreparedStatement prepare(String sql) {
        List<String> parts = split(sql);
        String[] values = new String[parts.size() - 1];
        Statement[] active = new Statement[1];
        return (PreparedStatement) Proxy.newProxyInstance(PreparedStatement.class.getClassLoader(),
                new Class<?>[]{PreparedStatement.class}, (proxy, method, args) -> switch (method.getName()) {
                    case "setString", "setLong", "setInt", "setBoolean", "setDouble", "setObject" -> {
                        int index = (Integer) args[0] - 1;
                        if (index < 0 || index >= values.length) throw new SQLException("Quack parameter index out of bounds");
                        values[index] = expression(args[1]);
                        yield null;
                    }
                    case "executeQuery", "executeUpdate" -> {
                        if (active[0] != null) active[0].close();
                        var bound = new StringBuilder(parts.get(0));
                        for (int i = 0; i < values.length; i++) {
                            if (values[i] == null) throw new SQLException("Missing Quack SQL parameter " + (i + 1));
                            bound.append(values[i]).append(parts.get(i + 1));
                        }
                        active[0] = statement();
                        if (method.getName().equals("executeQuery")) yield active[0].executeQuery(bound.toString());
                        yield update(active[0], bound.toString());
                    }
                    case "close" -> {
                        if (active[0] != null) active[0].close();
                        active[0] = null;
                        yield null;
                    }
                    default -> throw new SQLFeatureNotSupportedException("Quack JDBC statement: " + method.getName());
                });
    }

    private static List<String> split(String sql) {
        List<String> parts = new ArrayList<>();
        char quote = 0;
        int start = 0;
        for (int i = 0; i < sql.length(); i++) {
            char c = sql.charAt(i);
            if (quote != 0) {
                if (c == quote && i + 1 < sql.length() && sql.charAt(i + 1) == quote) i++;
                else if (c == quote) quote = 0;
            } else if (c == '\'' || c == '"') {
                quote = c;
            } else if (c == '?') {
                parts.add(sql.substring(start, i));
                start = i + 1;
            }
        }
        parts.add(sql.substring(start));
        return parts;
    }

    static String expression(Object value) throws SQLException {
        if (value == null) return "NULL";
        if (value instanceof String text) {
            return "decode(from_hex('" + HexFormat.of().formatHex(text.getBytes(StandardCharsets.UTF_8)) + "'))";
        }
        if (value instanceof Boolean) return value.toString();
        if (value instanceof Integer) return "CAST(" + value + " AS INTEGER)";
        if (value instanceof Long) return "CAST(" + value + " AS BIGINT)";
        if (value instanceof Double number) return "CAST('" + number + "' AS DOUBLE)";
        throw new SQLFeatureNotSupportedException("Unsupported Quack parameter type: " + value.getClass().getSimpleName());
    }

    // Used for startup SQL grammar that requires a literal, never for telemetry data.
    static String literal(String value) {
        return "'" + value.replace("'", "''") + "'";
    }

    static void execute(Connection conn, String sql) throws SQLException {
        try (Statement statement = conn.createStatement()) { statement.execute(sql); }
    }

    private static int update(Statement statement, String sql) throws SQLException {
        if (!statement.execute(sql)) return Math.max(0, statement.getUpdateCount());
        // Quack exposes the remote DML update count as a one-column result set.
        try (var result = statement.getResultSet()) {
            var metadata = result.getMetaData();
            if (metadata.getColumnCount() != 1 || !metadata.getColumnLabel(1).equalsIgnoreCase("Count")) {
                throw new SQLException("Unexpected Quack update result");
            }
            return result.next() ? result.getInt(1) : 0;
        }
    }
}
