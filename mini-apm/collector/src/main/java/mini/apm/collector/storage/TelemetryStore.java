package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;

import java.io.IOException;
import java.util.List;

public interface TelemetryStore extends AutoCloseable {

    void add(TelemetryType type, JsonNode node) throws IOException;

    TraceList listTraces(int limit) throws IOException;

    default TraceList queryTraces(TraceQuery query) throws IOException {
        return listTraces(query.limit());
    }

    TraceDetail getTrace(String traceId) throws IOException;

    MetricSnapshots getMetrics(String service, int limit) throws IOException;

    default MetricSnapshots queryMetrics(MetricQuery query) throws IOException {
        return getMetrics(query.service(), query.limit());
    }

    ProcessList getProcesses() throws IOException;

    EventList listEvents(int limit) throws IOException;

    default JsonNode getOverview(long fromMs, long toMs, String service) throws IOException {
        throw new UnsupportedOperationException("overview not supported");
    }

    default JsonNode getTopology(long fromMs, long toMs) throws IOException {
        throw new UnsupportedOperationException("topology not supported");
    }

    default JsonNode getAlerts(int limit) throws IOException {
        return getAlerts(limit, null, null);
    }

    default JsonNode getAlerts(int limit, String status, String before) throws IOException {
        throw new UnsupportedOperationException("alerts not supported");
    }

    default String upsertAlertRule(JsonNode rule) throws IOException {
        throw new UnsupportedOperationException("alerts not supported");
    }

    default boolean deleteAlertRule(String id) throws IOException {
        throw new UnsupportedOperationException("alerts not supported");
    }

    default boolean ackAlertEvent(String id) throws IOException {
        throw new UnsupportedOperationException("alerts not supported");
    }

    default int evaluateAlerts() throws IOException {
        return 0;
    }

    default JsonNode getSystemStatus() throws IOException {
        throw new UnsupportedOperationException("system status not supported");
    }

    default long purgeOlderThan(long cutoffMs) throws IOException {
        return 0;
    }

    @Override
    default void close() throws IOException {
    }

    record TraceQuery(String service, String participantService, String participantInstance,
                      Boolean error, Long minDurationMicros, Long maxDurationMicros,
                      Long fromMicros, Long toMicros, String traceId, String q,
                      int limit, String cursor) {
        public static TraceQuery ofLimit(int limit) {
            return new TraceQuery(null, null, null, null, null, null, null, null,
                    null, null, limit, null);
        }
    }

    record MetricQuery(String service, String instance, Long fromMs, Long toMs, int limit) {
        public static MetricQuery ofLimit(String service, int limit) {
            return new MetricQuery(service, null, null, null, limit);
        }
    }

    record TraceSummary(String traceId, String service, String instance, String rootName,
                        long startMicros, long durationMicros, boolean error, int spanCount,
                        String rootSpanId, int serviceCount) {
    }

    record TraceList(List<TraceSummary> traces, String nextCursor, boolean hasMore) {
    }

    record ServiceInfo(String service, String instance, String language) {
    }

    record RootInfo(String service, String instance, String rootSpanId) {
    }

    record TraceDetail(String traceId, String service, List<JsonNode> spans,
                       List<ServiceInfo> services, List<RootInfo> roots,
                       long startMicros, long durationMicros, boolean error) {
    }

    record MetricSnapshots(String service, List<JsonNode> snapshots, boolean truncated) {
    }

    record ProcessList(List<JsonNode> processes) {
    }

    record EventList(List<JsonNode> events) {
    }
}
