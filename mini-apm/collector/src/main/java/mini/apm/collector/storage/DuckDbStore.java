package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import mini.apm.collector.storage.TelemetryStore.MetricQuery;
import mini.apm.collector.storage.TelemetryStore.TraceQuery;
import mini.apm.collector.storage.TelemetryStore.EventList;
import mini.apm.collector.storage.TelemetryStore.MetricSnapshots;
import mini.apm.collector.storage.TelemetryStore.ProcessList;
import mini.apm.collector.storage.TelemetryStore.TraceDetail;
import mini.apm.collector.storage.TelemetryStore.TraceList;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

public final class DuckDbStore implements TelemetryStore {

    private static final int SCHEMA_VERSION = 2;
    public record Settings(int queueCapacity, int batchSize, int flushMs, int writeTimeoutMs,
                           int threads, int memoryMb, int tempLimitMb) {
        public static Settings defaults() {
            return new Settings(10_000, 500, 10, 10_000, 0, 0, 0);
        }
    }
    private static final WriteRequest POISON = new WriteRequest(null, null, null);

    private final Path dbFile;
    private final long startedAtMs = System.currentTimeMillis();
    private final AtomicLong totalWrites = new AtomicLong();
    private final AtomicLong failedWrites = new AtomicLong();
    private final Connection writeConnection;
    private final Connection readConnection;
    private final QuackJdbc quackWrite;
    private final QuackJdbc quackRead;
    private final AtomicLong quackTelemetryBatches = new AtomicLong();
    private final Settings settings;
    private final ArrayBlockingQueue<WriteRequest> queue;
    private final Object admissionLock = new Object();
    private final Map<String, PreparedStatement> writerStatements = new HashMap<>();
    private final AtomicLong committedBatches = new AtomicLong();
    private final AtomicLong rolledBackBatches = new AtomicLong();
    private final AtomicLong rejectedWrites = new AtomicLong();
    private final AtomicBoolean accepting = new AtomicBoolean(true);
    private final Thread writer;
    private volatile StorageException writerFailure;

    public DuckDbStore(Path file) throws IOException {
        this(file, Settings.defaults());
    }

    public DuckDbStore(Path file, Settings settings) throws IOException {
        this(file, settings, null);
    }

    public static DuckDbStore remote(Settings settings, String uri, String extensions, String tokenFile) throws IOException {
        return new DuckDbStore(null, settings, QuackJdbc.config(uri, extensions, tokenFile));
    }

    private DuckDbStore(Path file, Settings settings, QuackJdbc.Config remote) throws IOException {
        this.settings = Objects.requireNonNull(settings, "settings");
        this.queue = new ArrayBlockingQueue<>(settings.queueCapacity());
        this.dbFile = remote == null ? Objects.requireNonNull(file, "file").toAbsolutePath() : null;
        if (dbFile != null) Files.createDirectories(dbFile.getParent());
        this.quackWrite = remote == null ? null : new QuackJdbc(remote);
        this.quackRead = remote == null ? null : new QuackJdbc(remote);
        Connection write = null;
        Connection read = null;
        try {
            Class.forName("org.duckdb.DuckDBDriver");
            String url = "jdbc:duckdb:" + dbFile;
            if (quackWrite == null) {
                write = DriverManager.getConnection(url);
                try (Statement configure = write.createStatement()) {
                    if (settings.threads() > 0) configure.execute("SET threads = " + settings.threads());
                    if (settings.memoryMb() > 0) configure.execute("SET memory_limit = '" + settings.memoryMb() + " MB'");
                    if (settings.tempLimitMb() > 0) configure.execute("SET max_temp_directory_size = '" + settings.tempLimitMb() + " MB'");
                }
            } else {
                write = quackWrite.connection();
                quackWrite.connect();
            }
            write.setAutoCommit(false);
            this.writeConnection = write;
            initializeSchema();
            if (quackRead == null) {
                read = DriverManager.getConnection(url);
            } else {
                read = quackRead.connection();
                quackRead.connect();
            }
            this.readConnection = read;
        } catch (ClassNotFoundException | SQLException e) {
            closeQuietly(read);
            closeQuietly(write);
            throw new StorageException("cannot open DuckDB storage", e);
        }
        writer = new Thread(this::runWriter, "mini-apm-duckdb-writer");
        writer.setDaemon(true);
        writer.start();
    }

    private void initializeSchema() throws SQLException {
        try (Statement s = writeConnection.createStatement()) {
            s.execute("CREATE TABLE IF NOT EXISTS schema_meta ("
                    + "id INTEGER PRIMARY KEY, schema_version INTEGER NOT NULL, updated_at_ms BIGINT NOT NULL)");
            s.execute("CREATE TABLE IF NOT EXISTS traces ("
                    + "trace_id VARCHAR NOT NULL, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,"
                    + "root_span_id VARCHAR NOT NULL, root_name VARCHAR NOT NULL,"
                    + "start_micros BIGINT NOT NULL, duration_micros BIGINT NOT NULL,"
                    + "error BOOLEAN NOT NULL, span_count INTEGER NOT NULL, ingested_at_ms BIGINT NOT NULL,"
                    + "PRIMARY KEY (trace_id, service, instance, root_span_id))");
            s.execute("CREATE TABLE IF NOT EXISTS spans ("
                    + "trace_id VARCHAR NOT NULL, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,"
                    + "root_span_id VARCHAR NOT NULL, span_id VARCHAR NOT NULL, parent_id VARCHAR,"
                    + "kind VARCHAR NOT NULL, component VARCHAR NOT NULL, name VARCHAR NOT NULL,"
                    + "start_micros BIGINT NOT NULL, duration_micros BIGINT NOT NULL,"
                    + "error BOOLEAN NOT NULL, tags_json VARCHAR NOT NULL,"
                    + "PRIMARY KEY (trace_id, service, instance, span_id))");
            s.execute("CREATE TABLE IF NOT EXISTS metrics ("
                    + "service VARCHAR NOT NULL, instance VARCHAR NOT NULL, language VARCHAR,"
                    + "timestamp_ms BIGINT NOT NULL, metric_name VARCHAR NOT NULL, metric_type VARCHAR NOT NULL,"
                    + "value DOUBLE NOT NULL, labels_json VARCHAR NOT NULL, labels_hash VARCHAR NOT NULL,"
                    + "PRIMARY KEY (service, instance, timestamp_ms, metric_name, labels_hash))");
            s.execute("CREATE TABLE IF NOT EXISTS events ("
                    + "event_id VARCHAR PRIMARY KEY, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,"
                    + "timestamp_ms BIGINT NOT NULL, event_type VARCHAR NOT NULL, message VARCHAR,"
                    + "payload_json VARCHAR NOT NULL)");
            s.execute("CREATE TABLE IF NOT EXISTS processes ("
                    + "service VARCHAR NOT NULL, instance VARCHAR NOT NULL, language VARCHAR,"
                    + "pid BIGINT, host VARCHAR, runtime VARCHAR, started_at_ms BIGINT,"
                    + "last_seen_ms BIGINT NOT NULL, payload_json VARCHAR NOT NULL,"
                    + "PRIMARY KEY (service, instance))");
            s.execute("CREATE TABLE IF NOT EXISTS migration_state ("
                    + "source_file VARCHAR PRIMARY KEY, committed_offset BIGINT NOT NULL,"
                    + "imported_count BIGINT NOT NULL, completed_at_ms BIGINT, source_fingerprint VARCHAR)");
            boolean hasRuleTable;
            try (ResultSet rs = s.executeQuery("SELECT 1 FROM information_schema.tables "
                    + "WHERE table_schema=current_schema() AND table_name='alert_rules'")) {
                hasRuleTable = rs.next();
            }
            s.execute("CREATE TABLE IF NOT EXISTS alert_rules ("
                    + "id VARCHAR PRIMARY KEY, name VARCHAR NOT NULL, service VARCHAR NOT NULL,"
                    + "metric VARCHAR NOT NULL, operator VARCHAR NOT NULL, threshold DOUBLE NOT NULL,"
                    + "window_minutes INTEGER NOT NULL, severity VARCHAR NOT NULL, enabled BOOLEAN NOT NULL,"
                    + "created_at_ms BIGINT NOT NULL, updated_at_ms BIGINT NOT NULL)");
            s.execute("CREATE TABLE IF NOT EXISTS alert_events ("
                    + "id VARCHAR PRIMARY KEY, rule_id VARCHAR NOT NULL, rule_name VARCHAR NOT NULL,"
                    + "service VARCHAR NOT NULL, metric VARCHAR NOT NULL, actual_value DOUBLE NOT NULL,"
                    + "threshold DOUBLE NOT NULL, severity VARCHAR NOT NULL, status VARCHAR NOT NULL,"
                    + "message VARCHAR NOT NULL, triggered_at_ms BIGINT NOT NULL, acked_at_ms BIGINT)");
            s.execute("CREATE INDEX IF NOT EXISTS idx_traces_start ON traces(start_micros, trace_id)");
            s.execute("CREATE INDEX IF NOT EXISTS idx_spans_trace ON spans(trace_id)");
            s.execute("CREATE INDEX IF NOT EXISTS idx_metrics_query ON metrics(service, metric_name, timestamp_ms)");
            int version;
            try (ResultSet rs = s.executeQuery("SELECT schema_version FROM schema_meta WHERE id=1")) {
                version = rs.next() ? rs.getInt(1) : 0;
            }
            if (version < 0 || version > SCHEMA_VERSION) {
                throw new SQLException("unsupported schema version: " + version);
            }
            if (version < 2) {
                DuckDbAlerts.upgradeLifecycle(writeConnection);
                if (!hasRuleTable) {
                    DuckDbAlerts.seedDefaultRules(writeConnection);
                }
                try (PreparedStatement update = writeConnection.prepareStatement(
                        "INSERT OR REPLACE INTO schema_meta VALUES (1, ?, ?)")) {
                    update.setInt(1, SCHEMA_VERSION);
                    update.setLong(2, System.currentTimeMillis());
                    update.executeUpdate();
                }
            }
            writeConnection.commit();
        } catch (SQLException e) {
            rollbackQuietly();
            throw e;
        }
    }

    @Override
    public void add(TelemetryType type, JsonNode node) throws IOException {
        validate(type, node);
        submitWrite(new WriteRequest(type, node, null));
    }

    CompletableFuture<Object> enqueueAsync(TelemetryType type, JsonNode node) throws IOException {
        validate(type, node);
        return enqueue(new WriteRequest(type, node, null));
    }

    private Object executeWriteWork(SqlWork work) throws IOException {
        return submitWrite(new WriteRequest(null, null, work));
    }

    private CompletableFuture<Object> enqueue(WriteRequest request) throws IOException {
        synchronized (admissionLock) {
            StorageException failure = writerFailure;
            if (!accepting.get() || failure != null || !writer.isAlive()) {
                rejectedWrites.incrementAndGet();
                failedWrites.incrementAndGet();
                throw failure != null ? failure : new StorageException("storage is not accepting writes");
            }
            if (!queue.offer(request)) {
                rejectedWrites.incrementAndGet();
                failedWrites.incrementAndGet();
                throw new StorageException("storage write queue is full");
            }
            return request.done;
        }
    }

    private Object submitWrite(WriteRequest request) throws IOException {
        CompletableFuture<Object> completion = enqueue(request);
        try {
            return completion.get(settings.writeTimeoutMs(), TimeUnit.MILLISECONDS);
        } catch (TimeoutException e) {
            failedWrites.incrementAndGet();
            throw new StorageException("storage write timed out", e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            failedWrites.incrementAndGet();
            throw new StorageException("storage write interrupted", e);
        } catch (ExecutionException e) {
            failedWrites.incrementAndGet();
            Throwable cause = e.getCause();
            if (cause instanceof IllegalArgumentException iae) {
                throw iae;
            }
            if (cause instanceof IOException io) {
                throw io;
            }
            throw new StorageException("storage write failed", cause);
        }
    }

    private void runWriter() {
        try {
            while (true) {
                WriteRequest first = queue.take();
                if (first == POISON) {
                    return;
                }
                List<WriteRequest> batch = new ArrayList<>(settings.batchSize());
                batch.add(first);
                boolean stop = false;
                long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(settings.flushMs());
                while (batch.size() < settings.batchSize() && !stop) {
                    long remaining = deadline - System.nanoTime();
                    if (remaining <= 0) {
                        break;
                    }
                    WriteRequest next = queue.poll(remaining, TimeUnit.NANOSECONDS);
                    if (next == null) {
                        break;
                    }
                    if (next == POISON) {
                        stop = true;
                    } else {
                        batch.add(next);
                    }
                }
                try {
                    List<Object> results = writeBatch(batch);
                    committedBatches.incrementAndGet();
                    totalWrites.addAndGet(batch.size());
                    for (int i = 0; i < batch.size(); i++) {
                        batch.get(i).done.complete(results.get(i));
                    }
                } catch (Throwable e) {
                    rolledBackBatches.incrementAndGet();
                    rollbackQuietly();
                    if (quackWrite != null) quackWrite.reset();
                    for (WriteRequest request : batch) {
                        request.done.completeExceptionally(e);
                    }
                    if (e instanceof Error error) {
                        throw error;
                    }
                }
                if (stop) {
                    return;
                }
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            writerFailure = new StorageException("storage writer interrupted", e);
        } catch (Throwable e) {
            writerFailure = new StorageException("storage writer failed", e);
        } finally {
            synchronized (admissionLock) {
                failQueued(writerFailure == null ? new StorageException("storage writer stopped") : writerFailure);
            }
            for (PreparedStatement statement : writerStatements.values()) {
                try {
                    statement.close();
                } catch (SQLException ignored) {
                }
            }
        }
    }

    private List<Object> writeBatch(List<WriteRequest> batch) throws SQLException {
        if (quackWrite != null) return writeRemoteBatch(batch);
        List<Object> results = new ArrayList<>(batch.size());
        try {
            for (WriteRequest request : batch) {
                if (request.work != null) {
                    results.add(request.work.run(writeConnection));
                    continue;
                }
                long now = System.currentTimeMillis();
                switch (request.type) {
                    case TRACES -> writeTrace(request.node, now);
                    case METRICS -> writeMetrics(request.node);
                    case EVENTS -> writeEvent(request.node);
                    case PROCESSES -> writeProcess(request.node, now);
                }
                touchProcess(request.node, now);
                results.add(null);
            }
            writeConnection.commit();
            return results;
        } catch (SQLException e) {
            rollbackQuietly();
            throw e;
        }
    }

    private List<Object> writeRemoteBatch(List<WriteRequest> batch) throws SQLException {
        List<Object> results = new ArrayList<>(batch.size());
        QuackBatch telemetry = null;
        int flushed = 0;
        for (WriteRequest request : batch) {
            if (request.work != null) {
                if (telemetry != null) {
                    telemetry.flush();
                    flushed++;
                    telemetry = null;
                }
                results.add(request.work.run(writeConnection));
                continue;
            }
            if (telemetry == null) telemetry = new QuackBatch(writeConnection);
            telemetry.add(request.type, request.node);
            results.add(null);
        }
        if (telemetry != null) {
            telemetry.flush();
            flushed++;
        }
        writeConnection.commit();
        quackTelemetryBatches.addAndGet(flushed);
        return results;
    }

    private <T> T read(ReadWork<T> work) throws IOException {
        try {
            return work.run();
        } catch (StorageException e) {
            if (quackRead != null) quackRead.reset();
            throw e;
        }
    }

    @FunctionalInterface
    private interface ReadWork<T> {
        T run() throws IOException;
    }

    private PreparedStatement writerStatement(String sql) throws SQLException {
        PreparedStatement statement = writerStatements.get(sql);
        if (statement == null) {
            statement = writeConnection.prepareStatement(sql);
            writerStatements.put(sql, statement);
        }
        return statement;
    }

    private void writeTrace(JsonNode node, long now) throws SQLException {
        String traceId = node.get("traceId").textValue();
        String service = node.get("service").textValue();
        String instance = node.get("instance").textValue();
        String rootSpanId = node.get("rootSpanId").textValue();
        JsonNode root = rootSpan(node);
        String rootName = root.get("name").textValue();
        long startMicros = root.get("startMicros").longValue();
        long durationMicros = root.get("durationMicros").longValue();
        boolean error = traceError(node.get("spans"));
        int spanCount = node.get("spans").size();

        PreparedStatement query = writerStatement(
                "SELECT root_name,start_micros,duration_micros,error,span_count FROM traces "
                        + "WHERE trace_id=? AND service=? AND instance=? AND root_span_id=?");
        query.setString(1, traceId);
        query.setString(2, service);
        query.setString(3, instance);
        query.setString(4, rootSpanId);
        try (ResultSet rs = query.executeQuery()) {
            if (rs.next()) {
                boolean same = rootName.equals(rs.getString(1)) && startMicros == rs.getLong(2)
                        && durationMicros == rs.getLong(3) && error == rs.getBoolean(4)
                        && spanCount == rs.getInt(5);
                if (!same) {
                    throw new SQLException("conflicting trace content for " + traceId);
                }
            } else {
                insertTrace(node, root, now, error);
            }
        }
        for (JsonNode span : node.get("spans")) {
            writeSpan(node, span);
        }
    }

    private void insertTrace(JsonNode node, JsonNode root, long now, boolean error) throws SQLException {
        PreparedStatement insert = writerStatement(
                "INSERT INTO traces VALUES (?,?,?,?,?,?,?,?,?,?)");
        insert.setString(1, node.get("traceId").textValue());
        insert.setString(2, node.get("service").textValue());
        insert.setString(3, node.get("instance").textValue());
        insert.setString(4, node.get("rootSpanId").textValue());
        insert.setString(5, root.get("name").textValue());
        insert.setLong(6, root.get("startMicros").longValue());
        insert.setLong(7, root.get("durationMicros").longValue());
        insert.setBoolean(8, error);
        insert.setInt(9, node.get("spans").size());
        insert.setLong(10, now);
        insert.executeUpdate();
    }

    private void writeSpan(JsonNode trace, JsonNode span) throws SQLException {
        String traceId = trace.get("traceId").textValue();
        String service = trace.get("service").textValue();
        String instance = trace.get("instance").textValue();
        String spanId = span.get("spanId").textValue();
        PreparedStatement query = writerStatement(
                "SELECT root_span_id,parent_id,kind,component,name,start_micros,duration_micros,error,tags_json "
                        + "FROM spans WHERE trace_id=? AND service=? AND instance=? AND span_id=?");
        query.setString(1, traceId);
        query.setString(2, service);
        query.setString(3, instance);
        query.setString(4, spanId);
        try (ResultSet rs = query.executeQuery()) {
            if (rs.next()) {
                boolean same = trace.get("rootSpanId").textValue().equals(rs.getString(1))
                        && Objects.equals(nullableText(span, "parentId"), rs.getString(2))
                        && span.get("kind").textValue().equals(rs.getString(3))
                        && span.get("component").textValue().equals(rs.getString(4))
                        && span.get("name").textValue().equals(rs.getString(5))
                        && span.get("startMicros").longValue() == rs.getLong(6)
                        && span.get("durationMicros").longValue() == rs.getLong(7)
                        && span.path("error").asBoolean(false) == rs.getBoolean(8)
                        && jsonEquals(rs.getString(9), span.get("tags"));
                if (!same) {
                    throw new SQLException("conflicting span content for " + spanId);
                }
                return;
            }
        }
        PreparedStatement insert = writerStatement(
                "INSERT INTO spans VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)");
        insert.setString(1, traceId);
        insert.setString(2, service);
        insert.setString(3, instance);
        insert.setString(4, trace.get("rootSpanId").textValue());
        insert.setString(5, spanId);
        insert.setString(6, nullableText(span, "parentId"));
        insert.setString(7, span.get("kind").textValue());
        insert.setString(8, span.get("component").textValue());
        insert.setString(9, span.get("name").textValue());
        insert.setLong(10, span.get("startMicros").longValue());
        insert.setLong(11, span.get("durationMicros").longValue());
        insert.setBoolean(12, span.path("error").asBoolean(false));
        insert.setString(13, span.get("tags").toString());
        insert.executeUpdate();
    }

    private void writeMetrics(JsonNode node) throws SQLException {
        String service = node.get("service").textValue();
        String instance = node.get("instance").textValue();
        String language = nullableText(node, "language");
        long timestamp = node.get("timestamp").longValue();
        for (JsonNode metric : node.get("metrics")) {
            String name = metric.get("name").textValue();
            String labelsHash = JsonSupport.sha256(JsonSupport.canonical(metric.get("labels")));
            PreparedStatement query = writerStatement(
                    "SELECT metric_type,value,labels_json,language FROM metrics "
                            + "WHERE service=? AND instance=? AND timestamp_ms=? AND metric_name=? AND labels_hash=?");
            query.setString(1, service);
            query.setString(2, instance);
            query.setLong(3, timestamp);
            query.setString(4, name);
            query.setString(5, labelsHash);
            try (ResultSet rs = query.executeQuery()) {
                if (rs.next()) {
                    boolean same = metric.get("type").textValue().equals(rs.getString(1))
                            && Double.compare(metric.get("value").doubleValue(), rs.getDouble(2)) == 0
                            && jsonEquals(rs.getString(3), metric.get("labels"))
                            && Objects.equals(language, rs.getString(4));
                    if (!same) {
                        throw new SQLException("conflicting metric content for " + name);
                    }
                    continue;
                }
            }
            PreparedStatement insert = writerStatement(
                    "INSERT INTO metrics VALUES (?,?,?,?,?,?,?,?,?)");
            insert.setString(1, service);
            insert.setString(2, instance);
            insert.setString(3, language);
            insert.setLong(4, timestamp);
            insert.setString(5, name);
            insert.setString(6, metric.get("type").textValue());
            insert.setDouble(7, metric.get("value").doubleValue());
            insert.setString(8, metric.get("labels").toString());
            insert.setString(9, labelsHash);
            insert.executeUpdate();
        }
    }

    private void writeEvent(JsonNode node) throws SQLException {
        String eventId = JsonSupport.sha256(JsonSupport.canonical(node));
        PreparedStatement query = writerStatement(
                "SELECT payload_json FROM events WHERE event_id=?");
        query.setString(1, eventId);
        try (ResultSet rs = query.executeQuery()) {
            if (rs.next()) {
                if (!jsonEquals(rs.getString(1), node)) {
                    throw new SQLException("conflicting event content for " + eventId);
                }
                return;
            }
        }
        PreparedStatement insert = writerStatement(
                "INSERT INTO events VALUES (?,?,?,?,?,?,?)");
        insert.setString(1, eventId);
        insert.setString(2, node.get("service").textValue());
        insert.setString(3, node.get("instance").textValue());
        insert.setLong(4, node.get("timestamp").longValue());
        insert.setString(5, node.get("type").textValue());
        insert.setString(6, nullableText(node, "message"));
        insert.setString(7, node.toString());
        insert.executeUpdate();
    }

    private void writeProcess(JsonNode node, long now) throws SQLException {
        int updated;
        PreparedStatement update = writerStatement(
                "UPDATE processes SET language=?,pid=?,host=?,runtime=?,started_at_ms=?,last_seen_ms=?,payload_json=? "
                        + "WHERE service=? AND instance=?");
        setProcessValues(node, now, update);
        update.setString(8, node.get("service").textValue());
        update.setString(9, node.get("instance").textValue());
        updated = update.executeUpdate();
        if (updated == 0) {
            PreparedStatement insert = writerStatement(
                    "INSERT INTO processes VALUES (?,?,?,?,?,?,?,?,?)");
            insert.setString(1, node.get("service").textValue());
            insert.setString(2, node.get("instance").textValue());
            insert.setString(3, nullableText(node, "language"));
            insert.setObject(4, nullableLong(node, "pid"));
            insert.setString(5, nullableText(node, "host"));
            insert.setString(6, nullableText(node, "runtime"));
            insert.setObject(7, nullableLong(node, "startedAt"));
            insert.setLong(8, now);
            insert.setString(9, node.toString());
            insert.executeUpdate();
        }
    }

    private static void setProcessValues(JsonNode node, long now, PreparedStatement statement) throws SQLException {
        statement.setString(1, nullableText(node, "language"));
        statement.setObject(2, nullableLong(node, "pid"));
        statement.setString(3, nullableText(node, "host"));
        statement.setString(4, nullableText(node, "runtime"));
        statement.setObject(5, nullableLong(node, "startedAt"));
        statement.setLong(6, now);
        statement.setString(7, node.toString());
    }

    private void touchProcess(JsonNode node, long now) throws SQLException {
        PreparedStatement update = writerStatement(
                "UPDATE processes SET last_seen_ms=? WHERE service=? AND instance=?");
        update.setLong(1, now);
        update.setString(2, node.get("service").textValue());
        update.setString(3, node.get("instance").textValue());
        update.executeUpdate();
    }

    @Override
    public synchronized TraceList listTraces(int limit) throws IOException {
        return queryTraces(TraceQuery.ofLimit(limit));
    }

    @Override
    public synchronized TraceList queryTraces(TraceQuery query) throws IOException {
        return read(() -> DuckDbQueries.traces(readConnection, query));
    }

    @Override
    public synchronized TraceDetail getTrace(String traceId) throws IOException {
        return read(() -> DuckDbQueries.trace(readConnection, traceId));
    }

    @Override
    public synchronized MetricSnapshots getMetrics(String service, int limit) throws IOException {
        return queryMetrics(MetricQuery.ofLimit(service, limit));
    }

    @Override
    public synchronized MetricSnapshots queryMetrics(MetricQuery query) throws IOException {
        return read(() -> DuckDbQueries.metrics(readConnection, query));
    }

    @Override
    public synchronized ProcessList getProcesses() throws IOException {
        return read(() -> DuckDbQueries.processes(readConnection));
    }

    @Override
    public synchronized EventList listEvents(int limit) throws IOException {
        return read(() -> queryEvents(limit));
    }

    private EventList queryEvents(int limit) throws IOException {
        List<JsonNode> events = new ArrayList<>();
        try (PreparedStatement query = readConnection.prepareStatement(
                "SELECT payload_json FROM events ORDER BY timestamp_ms DESC,event_id DESC LIMIT ?")) {
            query.setInt(1, Math.max(0, limit));
            try (ResultSet rs = query.executeQuery()) {
                while (rs.next()) {
                    events.add(JsonSupport.parse(rs.getString(1)));
                }
            }
            return new EventList(events);
        } catch (SQLException | IOException e) {
            throw new StorageException("event query failed", e);
        }
    }

    @Override
    public synchronized JsonNode getOverview(long fromMs, long toMs, String service) throws IOException {
        return read(() -> DuckDbAnalytics.overview(readConnection, fromMs, toMs, service));
    }

    @Override
    public synchronized JsonNode getTopology(long fromMs, long toMs) throws IOException {
        return read(() -> DuckDbAnalytics.topology(readConnection, fromMs, toMs));
    }

    @Override
    public synchronized JsonNode getAlerts(int limit, String status, String before) throws IOException {
        return read(() -> DuckDbAlerts.listAlerts(readConnection, limit, status, before));
    }

    @Override
    public String upsertAlertRule(JsonNode rule) throws IOException {
        return (String) executeWriteWork(conn -> DuckDbAlerts.upsertRule(conn, rule));
    }

    @Override
    public boolean deleteAlertRule(String id) throws IOException {
        return Boolean.TRUE.equals(executeWriteWork(conn -> DuckDbAlerts.deleteRule(conn, id)));
    }

    @Override
    public boolean ackAlertEvent(String id) throws IOException {
        return Boolean.TRUE.equals(executeWriteWork(conn -> DuckDbAlerts.ackEvent(conn, id)));
    }

    @Override
    public int evaluateAlerts() throws IOException {
        Object res = executeWriteWork(DuckDbAlerts::evaluate);
        return res instanceof Integer i ? i : 0;
    }

    @Override
    public synchronized JsonNode getSystemStatus() throws IOException {
        var result = read(() -> DuckDbAnalytics.storageStats(readConnection, dbFile, queue.size(),
                totalWrites.get(), failedWrites.get(), startedAtMs));
        result.put("queueCapacity", settings.queueCapacity());
        result.put("writeBatchSize", settings.batchSize());
        result.put("writeFlushMs", settings.flushMs());
        result.put("committedBatches", committedBatches.get());
        result.put("rolledBackBatches", rolledBackBatches.get());
        result.put("rejectedWrites", rejectedWrites.get());
        if (quackWrite != null) {
            result.put("backend", "quack");
            result.put("quackWriteConnections", quackWrite.connections());
            result.put("quackReadConnections", quackRead.connections());
            result.put("quackTelemetryBatches", quackTelemetryBatches.get());
            return result;
        }
        Path wal = dbFile.resolveSibling(dbFile.getFileName() + ".wal");
        try {
            result.put("walSizeBytes", Files.size(wal));
        } catch (java.nio.file.NoSuchFileException ignored) {
            result.put("walSizeBytes", 0);
        }
        return result;
    }

    @Override
    public long purgeOlderThan(long cutoffMs) throws IOException {
        long cutoffMicros = cutoffMs * 1000L;
        Object res = executeWriteWork(conn -> {
            long total = 0;
            try (PreparedStatement ps = conn.prepareStatement("DELETE FROM spans WHERE start_micros < ?")) {
                ps.setLong(1, cutoffMicros);
                total += ps.executeUpdate();
            }
            try (PreparedStatement ps = conn.prepareStatement("DELETE FROM traces WHERE start_micros < ?")) {
                ps.setLong(1, cutoffMicros);
                total += ps.executeUpdate();
            }
            try (PreparedStatement ps = conn.prepareStatement("DELETE FROM metrics WHERE timestamp_ms < ?")) {
                ps.setLong(1, cutoffMs);
                total += ps.executeUpdate();
            }
            try (PreparedStatement ps = conn.prepareStatement("DELETE FROM events WHERE timestamp_ms < ?")) {
                ps.setLong(1, cutoffMs);
                total += ps.executeUpdate();
            }
            return total;
        });
        return res instanceof Long l ? l : 0L;
    }

    @Override
    public void close() throws IOException {
        synchronized (admissionLock) {
            if (!accepting.getAndSet(false)) {
                return;
            }
        }
        StorageException failure = null;
        try {
            if (writer.isAlive()) {
                queue.put(POISON);
                writer.join(TimeUnit.SECONDS.toMillis(30));
                if (writer.isAlive()) {
                    failure = new StorageException("storage writer did not stop");
                }
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            failure = new StorageException("storage close interrupted", e);
        } finally {
            failQueued(new StorageException("storage closed"));
            try {
                readConnection.close();
                writeConnection.close();
            } catch (SQLException e) {
                if (failure == null) {
                    failure = new StorageException("storage close failed", e);
                }
            }
        }
        if (failure != null) {
            throw failure;
        }
    }

    private void failQueued(StorageException failure) {
        List<WriteRequest> pending = new ArrayList<>();
        queue.drainTo(pending);
        for (WriteRequest request : pending) {
            if (request != POISON) {
                request.done.completeExceptionally(failure);
            }
        }
    }

    private void rollbackQuietly() {
        try {
            writeConnection.rollback();
        } catch (SQLException ignored) {
        }
    }

    private static void closeQuietly(Connection connection) {
        if (connection != null) {
            try {
                connection.close();
            } catch (SQLException ignored) {
            }
        }
    }

    private static void validate(TelemetryType type, JsonNode node) {
        if (type == null || node == null || !node.isObject()) {
            throw new IllegalArgumentException("telemetry payload must be an object");
        }
        requiredText(node, "service");
        requiredText(node, "instance");
        switch (type) {
            case TRACES -> validateTrace(node);
            case METRICS -> validateMetrics(node);
            case EVENTS -> {
                requiredLong(node, "timestamp");
                requiredText(node, "type");
            }
            case PROCESSES -> {
            }
        }
    }

    private static void validateTrace(JsonNode node) {
        String traceId = requiredText(node, "traceId");
        String rootSpanId = requiredText(node, "rootSpanId");
        if (!traceId.matches("[0-9a-fA-F]{32}") || !rootSpanId.matches("[0-9a-fA-F]{16}")) {
            throw new IllegalArgumentException("invalid trace or root span id");
        }
        if (!node.path("spans").isArray() || node.get("spans").isEmpty()) {
            throw new IllegalArgumentException("spans must be a non-empty array");
        }
        for (JsonNode span : node.get("spans")) {
            if (!span.isObject() || !requiredText(span, "spanId").matches("[0-9a-fA-F]{16}")) {
                throw new IllegalArgumentException("invalid span id");
            }
            String parent = nullableText(span, "parentId");
            if (parent != null && !parent.matches("[0-9a-fA-F]{16}")) {
                throw new IllegalArgumentException("invalid parent span id");
            }
            requiredText(span, "kind");
            requiredText(span, "component");
            requiredText(span, "name");
            requiredLong(span, "startMicros");
            requiredLong(span, "durationMicros");
            if (!span.path("tags").isObject()) {
                throw new IllegalArgumentException("span tags must be an object");
            }
        }
        rootSpan(node);
    }

    private static void validateMetrics(JsonNode node) {
        requiredLong(node, "timestamp");
        if (!node.path("metrics").isArray()) {
            throw new IllegalArgumentException("metrics must be an array");
        }
        for (JsonNode metric : node.get("metrics")) {
            requiredText(metric, "name");
            requiredText(metric, "type");
            if (!metric.path("value").isNumber() || !metric.path("labels").isObject()) {
                throw new IllegalArgumentException("invalid metric value or labels");
            }
        }
    }

    static JsonNode rootSpan(JsonNode node) {
        String rootSpanId = node.get("rootSpanId").textValue();
        for (JsonNode span : node.get("spans")) {
            if (rootSpanId.equals(span.path("spanId").asText())) {
                return span;
            }
        }
        throw new IllegalArgumentException("rootSpanId is not present in spans");
    }

    static boolean traceError(JsonNode spans) {
        for (JsonNode span : spans) {
            if (span.path("error").asBoolean(false)) {
                return true;
            }
        }
        return false;
    }

    private static boolean jsonEquals(String json, JsonNode node) throws SQLException {
        try {
            return node.equals(JsonSupport.parse(json));
        } catch (IOException e) {
            throw new SQLException("invalid stored JSON", e);
        }
    }

    private static String requiredText(JsonNode node, String field) {
        String value = node.path(field).textValue();
        if (value == null || value.isBlank()) {
            throw new IllegalArgumentException(field + " is required");
        }
        return value;
    }

    private static long requiredLong(JsonNode node, String field) {
        JsonNode value = node.get(field);
        if (value == null || !value.isIntegralNumber() || !value.canConvertToLong()) {
            throw new IllegalArgumentException(field + " must be an integer");
        }
        return value.longValue();
    }

    static String nullableText(JsonNode node, String field) {
        JsonNode value = node.get(field);
        return value == null || value.isNull() ? null : value.asText();
    }

    static Long nullableLong(JsonNode node, String field) {
        JsonNode value = node.get(field);
        return value == null || !value.isIntegralNumber() || !value.canConvertToLong() ? null : value.longValue();
    }

    @FunctionalInterface
    private interface SqlWork {
        Object run(Connection conn) throws SQLException;
    }

    private static final class WriteRequest {
        private final TelemetryType type;
        private final JsonNode node;
        private final SqlWork work;
        private final CompletableFuture<Object> done = new CompletableFuture<>();

        private WriteRequest(TelemetryType type, JsonNode node, SqlWork work) {
            this.type = type;
            this.node = node;
            this.work = work;
        }
    }
}
