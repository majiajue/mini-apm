package mini.apm.collector;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import mini.apm.collector.storage.DuckDbStore;
import mini.apm.collector.storage.MemoryJsonlStore;
import mini.apm.collector.storage.TelemetryStore;
import mini.apm.collector.storage.TelemetryType;

import java.io.IOException;
import java.nio.file.Path;
import java.util.Objects;

public final class Store implements AutoCloseable {

    public enum Type {METRICS, TRACES, EVENTS, PROCESSES}

    private static final ObjectMapper MAPPER = new ObjectMapper();

    private final TelemetryStore store;

    public Store(Path dataDir) throws IOException {
        this(new DuckDbStore(dataDir.resolve("mini-apm.duckdb")));
    }

    public Store(TelemetryStore store) {
        this.store = Objects.requireNonNull(store, "store");
    }

    public static Store memoryJsonl(Path dataDir) throws IOException {
        return new Store(new MemoryJsonlStore(dataDir));
    }

    public void add(Type type, JsonNode node) throws IOException {
        store.add(TelemetryType.valueOf(type.name()), node);
    }

    /** 最近调用链摘要，新的在前。 */
    public String tracesJson(int limit) throws IOException {
        return write(store.listTraces(limit));
    }

    public String tracesJson(TelemetryStore.TraceQuery query) throws IOException {
        return write(store.queryTraces(query));
    }

    /** 同一 traceId 可能由多个服务各自上报（跨服务调用链），合并所有 span 返回。 */
    public String traceJson(String traceId) throws IOException {
        TelemetryStore.TraceDetail detail = store.getTrace(traceId);
        return detail == null ? null : write(detail);
    }

    public String metricsJson(String service, int limit) throws IOException {
        return write(store.getMetrics(service, limit));
    }

    public String metricsJson(TelemetryStore.MetricQuery query) throws IOException {
        return write(store.queryMetrics(query));
    }

    public String processesJson() throws IOException {
        return write(store.getProcesses());
    }

    public String eventsJson(int limit) throws IOException {
        return write(store.listEvents(limit));
    }

    public String overviewJson(long fromMs, long toMs, String service) throws IOException {
        return write(store.getOverview(fromMs, toMs, service));
    }

    public String topologyJson(long fromMs, long toMs) throws IOException {
        return write(store.getTopology(fromMs, toMs));
    }

    public String alertsJson(int limit) throws IOException {
        return alertsJson(limit, null, null);
    }

    public String alertsJson(int limit, String status, String before) throws IOException {
        return write(store.getAlerts(limit, status, before));
    }

    public String upsertAlertRule(JsonNode rule) throws IOException {
        return store.upsertAlertRule(rule);
    }

    public boolean deleteAlertRule(String id) throws IOException {
        return store.deleteAlertRule(id);
    }

    public boolean ackAlertEvent(String id) throws IOException {
        return store.ackAlertEvent(id);
    }

    public int evaluateAlerts() throws IOException {
        return store.evaluateAlerts();
    }

    public String systemStatusJson() throws IOException {
        return write(store.getSystemStatus());
    }

    public long purgeOlderThan(long cutoffMs) throws IOException {
        return store.purgeOlderThan(cutoffMs);
    }

    @Override
    public void close() throws IOException {
        store.close();
    }

    private static String write(Object o) {
        try {
            return MAPPER.writeValueAsString(o);
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
    }
}
