package mini.apm.agent;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

/** Run with -ea. No network, third-party dependencies or application class loader. */
public class ExportBufferCheck {
    public static void main(String[] args) throws Exception {
        if (!ExportBufferCheck.class.desiredAssertionStatus()) throw new IllegalArgumentException("use -ea");
        Path home = Files.createTempDirectory("agent-budget");
        assert AgentConfig.load(home, "test").queueBytes() == 4 * 1024 * 1024; // -Xmx128m
        Files.writeString(home.resolve("agent.conf"), "queue.bytes=131072\n");
        assert AgentConfig.load(home, "test").queueBytes() == 131072;
        Files.writeString(home.resolve("agent.conf"), "queue.bytes=2147483647\n");
        assert AgentConfig.load(home, "test").queueBytes() == 4 * 1024 * 1024;
        assert AgentConfig.load(home, "test").traceBatchWaitMs() == 0;
        Files.writeString(home.resolve("agent.conf"), "trace.batch.wait.ms=-1");
        assert AgentConfig.load(home, "test").traceBatchWaitMs() == 0;
        Files.writeString(home.resolve("agent.conf"), "trace.batch.wait.ms=4000");
        assert AgentConfig.load(home, "test").traceBatchWaitMs() == 100;
        Files.delete(home.resolve("agent.conf"));
        Files.delete(home);

        ExportBuffer buffer = new ExportBuffer(8, 16);
        buffer.offer("a", "日志🌍", false);
        buffer.offer("b", "1234", false);
        var batch = buffer.take(2, 100);
        assert batch.size() == 2 && buffer.stats().bytes() == 14;
        assert batch.get(0).path().equals("a") && batch.get(0).body().length == 10;
        buffer.offer("normal", "1", false);
        buffer.offer("error", "12", true);
        buffer.offer("no room", "1", true);
        buffer.offer("too wide", "峰".repeat(6), true);
        assert buffer.stats().capacityDrops() == 2 && buffer.stats().oversizeDrops() == 1;
        assert buffer.stats().bytes() == 16 && buffer.stats().pending() == 3;
        buffer.finish(batch.get(0), false);
        buffer.finish(batch.get(1), true);
        var last = buffer.take(1, 100).get(0);
        assert last.path().equals("error");
        buffer.finish(last, true);
        assert buffer.stats().bytes() == 0 && buffer.stats().sendDrops() == 1;
        assert buffer.stats().peakBytes() == 16 && buffer.stats().dropped() == 4;

        ExportBuffer count = new ExportBuffer(8, 2048);
        for (int i = 0; i < 100; i++) count.offer("normal", "a", false);
        assert count.stats().pending() == 7;
        count.offer("slow", "s", true);
        count.offer("over", "e", true);
        assert count.stats().pending() == 8 && count.stats().capacityDrops() == 94;

        ExportBuffer concurrent = new ExportBuffer(8192, 65536);
        var start = new CountDownLatch(1);
        var pool = Executors.newFixedThreadPool(16);
        for (int i = 0; i < 16; i++) {
            pool.submit(() -> {
                start.await();
                for (int j = 0; j < 1000; j++) concurrent.offer("trace", "x".repeat(64), true);
                return null;
            });
        }
        start.countDown();
        pool.shutdown();
        assert pool.awaitTermination(10, TimeUnit.SECONDS);
        assert concurrent.stats().pending() == 1024;
        assert concurrent.stats().capacityDrops() == 16000 - 1024;
        assert concurrent.stats().peakBytes() == 65536;
        concurrent.close();
        concurrent.offer("ignored", "a", true);
        for (var item : concurrent.take(8192, 100)) concurrent.finish(item, true);
        assert concurrent.take(1, 100).isEmpty();
        assert concurrent.stats().pending() == 0 && concurrent.stats().bytes() == 0;
        for (String reason : new String[]{"full", "important", "metrics", "closed"}) wakeExporter(reason);
        ExportBuffer timed = new ExportBuffer(128, 65536);
        long began = System.nanoTime();
        timed.offer(Exporter.TRACES, "a", false);
        assert timed.take(64, 100, 25).size() == 1;
        assert System.nanoTime() - began >= TimeUnit.MILLISECONDS.toNanos(24);
        System.out.println("PASS export buffer limits, UTF-8, reservations, concurrency, linger, release and shutdown");
    }

    private static void wakeExporter(String reason) throws Exception {
        ExportBuffer queue = new ExportBuffer(128, 65536);
        queue.offer(Exporter.TRACES, "first", false);
        var task = new java.util.concurrent.FutureTask<>(() -> queue.take(reason.equals("full") ? 3 : 64, 100, 10000));
        Thread consumer = new Thread(task);
        consumer.start();
        try {
            long until = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
            while (consumer.getState() != Thread.State.TIMED_WAITING && System.nanoTime() < until) Thread.sleep(1);
            assert consumer.getState() == Thread.State.TIMED_WAITING;
            queue.offer(Exporter.TRACES, "second", false);
            assert !task.isDone();
            switch (reason) {
                case "closed" -> queue.close();
                case "important" -> queue.offer(Exporter.TRACES, "error", true);
                case "metrics" -> queue.offer("/v1/metrics", "metrics", false);
                case "full" -> queue.offer(Exporter.TRACES, "third", false);
            }
            var batch = task.get(2, TimeUnit.SECONDS);
            assert batch.size() == (reason.equals("closed") ? 2 : 3);
            for (var item : batch) queue.finish(item, true);
            assert queue.stats().pending() == 0;
        } finally {
            queue.close();
            consumer.join(2000);
        }
    }
}
