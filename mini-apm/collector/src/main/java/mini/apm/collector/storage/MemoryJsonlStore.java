package mini.apm.collector.storage;

import com.fasterxml.jackson.databind.JsonNode;
import mini.apm.collector.storage.TelemetryStore.EventList;
import mini.apm.collector.storage.TelemetryStore.MetricSnapshots;
import mini.apm.collector.storage.TelemetryStore.ProcessList;
import mini.apm.collector.storage.TelemetryStore.TraceDetail;
import mini.apm.collector.storage.TelemetryStore.TraceList;
import mini.apm.collector.storage.TelemetryStore.TraceSummary;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** 内存环形缓冲 + JSONL 落盘。查询方法同步，规模小足够。 */
public final class MemoryJsonlStore implements TelemetryStore {

    private static final int CAP_TRACE = 50_000;
    private static final int CAP_METRICS_PER_SERVICE = 2000;
    private static final int CAP_EVENTS = 10_000;

    private final Path dataDir;
    private final ArrayDeque<JsonNode> traces = new ArrayDeque<>();
    private final Map<String, ArrayDeque<JsonNode>> metricsByService = new ConcurrentHashMap<>();
    private final Map<String, JsonNode> processes = new LinkedHashMap<>();
    private final ArrayDeque<JsonNode> events = new ArrayDeque<>();

    public MemoryJsonlStore(Path dataDir) throws IOException {
        this.dataDir = dataDir;
        Files.createDirectories(dataDir);
    }

    @Override
    public synchronized void add(TelemetryType type, JsonNode node) {
        switch (type) {
            case TRACES -> {
                traces.addLast(node);
                while (traces.size() > CAP_TRACE) {
                    traces.pollFirst();
                }
                persist("traces.jsonl", node);
            }
            case METRICS -> {
                String service = node.path("service").asText("unknown");
                ArrayDeque<JsonNode> dq = metricsByService.computeIfAbsent(service, k -> new ArrayDeque<>());
                synchronized (dq) {
                    dq.addLast(node);
                    while (dq.size() > CAP_METRICS_PER_SERVICE) {
                        dq.pollFirst();
                    }
                }
                persist("metrics.jsonl", node);
            }
            case PROCESSES -> {
                String key = node.path("service").asText("?") + "|" + node.path("instance").asText("?");
                processes.put(key, node);
                persist("processes.jsonl", node);
            }
            case EVENTS -> {
                events.addLast(node);
                while (events.size() > CAP_EVENTS) {
                    events.pollFirst();
                }
                persist("events.jsonl", node);
            }
        }
    }

    private void persist(String file, JsonNode node) {
        try {
            Files.write(dataDir.resolve(file),
                    (node.toString() + System.lineSeparator()).getBytes(StandardCharsets.UTF_8),
                    StandardOpenOption.CREATE, StandardOpenOption.APPEND);
        } catch (IOException ignored) {
        }
    }

    /** 最近调用链摘要，新的在前。 */
    @Override
    public synchronized TraceList listTraces(int limit) {
        List<TraceSummary> out = new ArrayList<>();
        Iterator<JsonNode> it = traces.descendingIterator();
        int n = 0;
        while (it.hasNext() && n < limit) {
            TraceSummary s = summarize(it.next());
            if (s != null) {
                out.add(s);
                n++;
            }
        }
        return new TraceList(out, null, false);
    }

    private static TraceSummary summarize(JsonNode t) {
        JsonNode spans = t.path("spans");
        if (!spans.isArray() || spans.isEmpty()) {
            return null;
        }
        JsonNode root = null;
        boolean error = false;
        for (JsonNode s : spans) {
            String parentId = s.path("parentId").asText("");
            if (parentId.isEmpty() && root == null) {
                root = s;
            }
            if (s.path("error").asBoolean(false)) {
                error = true;
            }
        }
        if (root == null) {
            root = spans.get(0);
        }
        return new TraceSummary(t.path("traceId").asText(), t.path("service").asText(),
                t.path("instance").asText(), root.path("name").asText(),
                root.path("startMicros").asLong(0), root.path("durationMicros").asLong(0),
                error, spans.size(), t.path("rootSpanId").asText(), 1);
    }

    /** 同一 traceId 可能由多个服务各自上报（跨服务调用链），合并所有 span 返回。 */
    @Override
    public synchronized TraceDetail getTrace(String traceId) {
        List<JsonNode> found = new ArrayList<>();
        for (JsonNode t : traces) {
            if (t.path("traceId").asText().equals(traceId)) {
                found.add(t);
            }
        }
        if (found.isEmpty()) {
            return null;
        }
        List<JsonNode> spans = new ArrayList<>();
        String service = found.get(0).path("service").asText();
        for (JsonNode t : found) {
            JsonNode sp = t.path("spans");
            if (sp.isArray()) {
                sp.forEach(spans::add);
            }
        }
        long start = Long.MAX_VALUE;
        long end = Long.MIN_VALUE;
        boolean error = false;
        for (JsonNode span : spans) {
            start = Math.min(start, span.path("startMicros").asLong(0));
            end = Math.max(end, span.path("startMicros").asLong(0) + span.path("durationMicros").asLong(0));
            error |= span.path("error").asBoolean(false);
        }
        long duration = spans.isEmpty() ? 0 : Math.max(0, end - start);
        return new TraceDetail(traceId, service, spans, List.of(), List.of(),
                spans.isEmpty() ? 0 : start, duration, error);
    }

    @Override
    public MetricSnapshots getMetrics(String service, int limit) {
        ArrayDeque<JsonNode> dq = metricsByService.get(service);
        List<JsonNode> snapshots = new ArrayList<>();
        if (dq != null) {
            synchronized (dq) {
                Iterator<JsonNode> it = dq.descendingIterator();
                ArrayDeque<JsonNode> tmp = new ArrayDeque<>();
                int n = 0;
                while (it.hasNext() && n < limit) {
                    tmp.addFirst(it.next());
                    n++;
                }
                snapshots.addAll(tmp);
            }
        }
        return new MetricSnapshots(service, snapshots, false);
    }

    @Override
    public synchronized ProcessList getProcesses() {
        return new ProcessList(new ArrayList<>(processes.values()));
    }

    @Override
    public synchronized EventList listEvents(int limit) {
        List<JsonNode> out = new ArrayList<>();
        Iterator<JsonNode> it = events.descendingIterator();
        while (it.hasNext() && out.size() < limit) {
            out.add(it.next());
        }
        return new EventList(out);
    }
}
