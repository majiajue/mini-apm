package fixture;

import java.io.IOException;
import java.net.HttpURLConnection;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.boot.autoconfigure.jdbc.DataSourceAutoConfiguration;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.*;

@SpringBootApplication(exclude = DataSourceAutoConfiguration.class)
@RestController
public class HttpWriteClient {
    private static final byte[] BODY = "NEVER_CAPTURE_请求".getBytes(StandardCharsets.UTF_8);

    public static void main(String[] args) { SpringApplication.run(HttpWriteClient.class, args); }

    @GetMapping("/ready")
    public String ready() { return "ready"; }

    @GetMapping("/echo/reads/{index}")
    public ResponseEntity<String> read(@RequestHeader(value = "traceparent", defaultValue = "missing") String parent) {
        return ResponseEntity.status(201).body(parent);
    }

    @RequestMapping(value = "/echo/{mode}/{index}", method = {RequestMethod.POST, RequestMethod.PUT})
    public ResponseEntity<String> echo(@PathVariable("mode") String mode,
                                       @RequestHeader(value = "traceparent", defaultValue = "missing") String parent,
                                       @RequestBody byte[] body) {
        if (!java.util.Arrays.equals(BODY, body)) throw new AssertionError("request body changed");
        return ResponseEntity.status(mode.equals("error") ? 500 : 201).body(parent);
    }

    private HttpURLConnection write(String mode, int index) throws IOException {
        var conn = (HttpURLConnection) URI.create("http://127.0.0.1:" + System.getProperty("fixture.port")
                + "/echo/" + mode + "/" + index).toURL().openConnection();
        conn.setConnectTimeout(3000);
        conn.setReadTimeout(5000);
        if (mode.equals("reads")) {
            if (conn.getResponseCode() != 201) throw new AssertionError("GET failed");
            return conn;
        }
        if (mode.equals("denied")) {
            try {
                conn.getOutputStream();
                throw new AssertionError("expected doOutput=false to fail");
            } catch (java.net.ProtocolException expected) {
                return conn;
            }
        }
        conn.setDoOutput(true);
        conn.setRequestProperty("Content-Type", "application/octet-stream");
        if (!mode.equals("implicit")) conn.setRequestMethod(mode.equals("put") ? "PUT" : "POST");
        if (mode.equals("chunked")) conn.setChunkedStreamingMode(8);
        else if (!mode.equals("buffered") && !mode.equals("abandon")) conn.setFixedLengthStreamingMode(BODY.length);
        try (var stream = conn.getOutputStream()) {
            if (stream != conn.getOutputStream()) throw new AssertionError("different output streams");
            stream.write(BODY);
        }
        return conn;
    }

    @GetMapping("/send/{mode}")
    public List<String> run(@PathVariable("mode") String mode) throws IOException {
        var connections = new ArrayList<HttpURLConnection>();
        var result = new ArrayList<String>();
        int count = switch (mode) {
            case "reverse", "reads" -> 2;
            case "over" -> 3;
            default -> 1;
        };
        try {
            for (int i = 0; i < count; i++) connections.add(write(mode, i));
            if (mode.equals("abandon") || mode.equals("denied")) return result;
            for (int i = count - 1; i >= 0; i--) {
                var conn = connections.get(i);
                int status = conn.getResponseCode();
                if (status != (mode.equals("error") ? 500 : 201)) throw new AssertionError("bad status " + status);
                try (var stream = status == 500 ? conn.getErrorStream() : conn.getInputStream()) {
                    result.add(new String(stream.readAllBytes(), StandardCharsets.UTF_8));
                }
            }
            return result;
        } finally {
            for (var conn : connections) conn.disconnect();
        }
    }
}
