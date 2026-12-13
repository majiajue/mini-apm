import java.io.BufferedOutputStream;
import java.io.DataOutputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.util.Arrays;
import java.util.Locale;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;

/** Local demo only. Usage: java scripts/LoadGen.java URL REQUESTS WORKERS WARMUP */
class LoadGen {
    public static void main(String[] args) throws Exception {
        if (args.length != 4) throw new IllegalArgumentException("URL REQUESTS WORKERS WARMUP");
        URI target = URI.create(args[0]);
        if (!"http".equals(target.getScheme()) || !"127.0.0.1".equals(target.getHost())
                || target.getUserInfo() != null || target.getPort() < 1) {
            throw new IllegalArgumentException("Use a local demo URL on http://127.0.0.1:PORT");
        }
        int requests = Integer.parseInt(args[1]);
        int workers = Integer.parseInt(args[2]);
        int warmup = Integer.parseInt(args[3]);
        if (workers < 1 || workers > 64 || requests < workers || requests > 1000000
                || warmup < 0 || warmup > 1000000) throw new IllegalArgumentException("Invalid load parameters");
        System.setProperty("http.maxConnections", Integer.toString(workers));
        URL url = target.toURL();
        var pool = Executors.newFixedThreadPool(workers);
        try {
            String timeline = System.getProperty("mini.load.timeline");
            for (int pass = 0; pass < 2; pass++) {
                int count = pass == 0 ? warmup : requests;
                if (count == 0) continue;
                var ready = new CountDownLatch(workers);
                var gate = new CountDownLatch(1);
                var jobs = new Future<?>[workers];
                long[] elapsed = new long[count];
                long[] started = pass == 1 && timeline != null ? new long[count] : null;
                for (int worker = 0; worker < workers; worker++) {
                    int offset = worker;
                    jobs[worker] = pool.submit(() -> {
                        ready.countDown();
                        gate.await();
                        for (int i = offset; i < count; i += workers) {
                            long start = System.nanoTime();
                            HttpURLConnection conn = (HttpURLConnection) url.openConnection();
                            conn.setInstanceFollowRedirects(false);
                            conn.setReadTimeout(10000);
                            conn.setConnectTimeout(3000);
                            int status = conn.getResponseCode();
                            if (status != 200) throw new IllegalStateException("HTTP " + status);
                            try (var response = conn.getInputStream()) {
                                response.transferTo(OutputStream.nullOutputStream());
                            }
                            elapsed[i] = System.nanoTime() - start;
                            if (started != null) started[i] = start;
                        }
                        return null;
                    });
                }
                if (!ready.await(10, TimeUnit.SECONDS)) throw new IllegalStateException("Workers not ready");
                long start = System.nanoTime();
                gate.countDown();
                for (var job : jobs) job.get();
                double seconds = (System.nanoTime() - start) / 1e9;
                if (started != null) {
                    // Store monotonic intervals before sorting. No file I/O during timed traffic.
                    try (var data = new DataOutputStream(new BufferedOutputStream(Files.newOutputStream(Path.of(timeline))))) {
                        for (int i = 0; i < count; i++) {
                            data.writeLong(started[i]);
                            data.writeLong(elapsed[i]);
                        }
                    }
                }
                Arrays.sort(elapsed);
                System.out.printf(Locale.ROOT,
                        "{\"requests\":%d,\"workers\":%d,\"rps\":%.2f,\"p50Ms\":%.3f,\"p95Ms\":%.3f,\"p99Ms\":%.3f}%n",
                        count, workers, count/seconds, percentile(elapsed, 50), percentile(elapsed, 95), percentile(elapsed, 99));
            }
        } finally {
            pool.shutdownNow();
        }
    }

    private static double percentile(long[] sorted, int percent) {
        return sorted[(sorted.length * percent + 99) / 100 - 1] / 1e6;
    }
}
