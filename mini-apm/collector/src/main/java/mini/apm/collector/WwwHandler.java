package mini.apm.collector;

import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpHandler;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/** 单页控制台（无外部 CDN 依赖）。 */
public final class WwwHandler implements HttpHandler {

    private static final byte[] PAGE = load();

    private static byte[] load() {
        try (InputStream in = WwwHandler.class.getResourceAsStream("/www/index.html")) {
            if (in == null) {
                return "<html><body>index.html missing</body></html>".getBytes(StandardCharsets.UTF_8);
            }
            return in.readAllBytes();
        } catch (IOException e) {
            return ("<html><body>index.html load failed: " + e + "</body></html>").getBytes(StandardCharsets.UTF_8);
        }
    }

    @Override
    public void handle(HttpExchange ex) throws IOException {
        String path = ex.getRequestURI().getPath();
        if ("/".equals(path) || "/index.html".equals(path)) {
            ex.getResponseHeaders().set("Content-Type", "text/html; charset=utf-8");
            ex.sendResponseHeaders(200, PAGE.length);
            try (java.io.OutputStream os = ex.getResponseBody()) {
                os.write(PAGE);
            }
            return;
        }
        CollectorMain.respond(ex, 404, "text/plain", "not found: " + path);
    }
}
