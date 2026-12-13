package mini.apm.agent;

import com.sun.net.httpserver.HttpServer;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.zip.GZIPInputStream;

import static java.nio.charset.StandardCharsets.UTF_8;

/** Check envelope sizes, retry identity and a rolling downgrade without a real database. */
public class ExportBatchCheck {
    private static final String HEADER = "X-Mini-Trace-Batch";
    private static final String TRACES = "/v1/traces";

    public static void main(String[] args) throws Exception {
        if (!ExportBatchCheck.class.desiredAssertionStatus()) throw new IllegalArgumentException("use -ea");
        var rows = new ArrayList<ExportBuffer.Payload>();
        rows.add(new ExportBuffer.Payload(TRACES, new byte[262140]));
        rows.add(new ExportBuffer.Payload(TRACES, new byte[1]));
        assert Exporter.groupEnd(rows, 0) == 2;
        rows.add(new ExportBuffer.Payload(TRACES, new byte[1]));
        assert Exporter.groupEnd(rows, 0) == 2;
        rows.add(new ExportBuffer.Payload("/v1/events", new byte[1]));
        assert Exporter.groupEnd(rows, 1) == 3;
        assert Exporter.groupEnd(rows, 3) == 4;
        for (int i = 0; i < 70; i++) rows.add(rows.get(2));
        assert Exporter.groupEnd(rows, 4) == 68;

        List<String> calls = new CopyOnWriteArrayList<>();
        List<byte[]> attempts = new CopyOnWriteArrayList<>();
        HttpServer sink = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 4);
        sink.createContext(TRACES, exchange -> {
            try (exchange) {
                byte[] gz = exchange.getRequestBody().readAllBytes();
                String body = decode(gz);
                boolean grouped = "1".equals(exchange.getRequestHeaders().getFirst(HEADER));
                calls.add((grouped ? "batch " : "single ") + body);
                if (grouped) attempts.add(gz);
                int index = calls.size();
                int status = index == 2 ? 503 : index == 5 ? 413 : 200;
                if (index <= 4) exchange.getResponseHeaders().add(HEADER, "1");
                exchange.sendResponseHeaders(status, -1);
            }
        });
        sink.start();
        Path dir = Files.createTempDirectory("batch-test");
        Path config = dir.resolve("agent.conf");
        Files.writeString(config, "collector.url=http://127.0.0.1:" + sink.getAddress().getPort() + "\nbatch.size=3\n");
        try {
            Exporter exporter = new Exporter(AgentConfig.load(dir, "test"));
            for (int i = 1; i <= 9; i++) exporter.enqueueTrace(Integer.toString(i), false);
            exporter.start();
            long until = System.nanoTime() + 10_000_000_000L;
            while (exporter.stats().pending() > 0 && System.nanoTime() < until) Thread.sleep(10);
            exporter.flushAndStop();
            assert calls.equals(List.of("single 1", "batch [2,3]", "batch [2,3]", "batch [4,5,6]",
                    "batch [7,8,9]", "single 7", "single 8", "single 9")) : calls;
            assert Arrays.equals(attempts.get(0), attempts.get(1));
            assert exporter.batchedTraces() == 5;
            assert exporter.stats().dropped() == 0 && exporter.stats().bytes() == 0;
            System.out.println("PASS negotiated trace batches, gzip retry, size bounds and downgrade");
        } finally {
            sink.stop(0);
            Files.delete(config);
            Files.delete(dir);
        }
    }

    private static String decode(byte[] bytes) throws IOException {
        try (var gzip = new GZIPInputStream(new java.io.ByteArrayInputStream(bytes))) {
            return new String(gzip.readAllBytes(), UTF_8);
        }
    }
}
