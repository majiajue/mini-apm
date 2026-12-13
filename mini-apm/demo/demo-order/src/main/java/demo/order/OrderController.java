package demo.order;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.Map;

@RestController
public class OrderController {

    private static final Logger LOG = LoggerFactory.getLogger(OrderController.class);
    private final JdbcTemplate jdbc;

    public OrderController(JdbcTemplate jdbc) {
        this.jdbc = jdbc;
    }

    @GetMapping("/api/orders/{id}")
    public Map<String, Object> order(@PathVariable int id,
                                     @RequestParam(defaultValue = "false") boolean fail,
                                     @RequestParam(defaultValue = "false") boolean slow) {
        LOG.info("Processing order {}", id);
        if (slow) {
            LOG.warn("Simulating a slow stock lookup for order {}", id);
            try {
                Thread.sleep(800);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        Map<String, Object> row = jdbc.queryForMap(
                "select id as \"id\", item as \"item\", stock_id as \"stockId\" from orders where id = ?", id);
        if (fail) {
            LOG.error("Order processing failed for order {}", id);
            throw new IllegalStateException("demo-order: simulated failure for order " + id);
        }
        int stockId = ((Number) row.get("stockId")).intValue();
        LOG.debug("Looking up stock {} for order {}", stockId, id);
        String stock = callStock(stockId);
        Map<String, Object> r = new LinkedHashMap<>();
        r.put("id", id);
        r.put("item", row.get("item"));
        r.put("stockId", stockId);
        r.put("stock", stock);
        LOG.info("Order {} loaded", id);
        return r;
    }

    /** M1 验证接口：bridge 应可见（bootstrap），ASM 与 agent-core 不可见（隔离）。 */
    @GetMapping("/agent/check")
    public Map<String, Object> agentCheck() {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("bridgeVisible", visible("mini.apm.bridge.Bridge"));
        m.put("asmVisible", visible("org.objectweb.asm.ClassReader"));
        m.put("agentCoreVisible", visible("mini.apm.agent.Agent"));
        return m;
    }

    @GetMapping("/api/health")
    public Map<String, Object> health() {
        LOG.info("Order service health check passed");
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("ok", true);
        return m;
    }

    private boolean visible(String cn) {
        try {
            Class.forName(cn);
            return true;
        } catch (ClassNotFoundException e) {
            return false;
        }
    }

    private String callStock(int stockId) {
        try {
            URL url = new URI("http://127.0.0.1:8082/api/stock/" + stockId).toURL();
            HttpURLConnection c = (HttpURLConnection) url.openConnection();
            c.setConnectTimeout(3000);
            c.setReadTimeout(5000);
            try (BufferedReader br = new BufferedReader(
                    new InputStreamReader(c.getInputStream(), StandardCharsets.UTF_8))) {
                StringBuilder b = new StringBuilder();
                String line;
                while ((line = br.readLine()) != null) {
                    b.append(line);
                }
                return b.toString();
            }
        } catch (Exception e) {
            throw new IllegalStateException("call demo-stock failed: " + e.getMessage(), e);
        }
    }
}
