package demo.stock;

import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.RestController;

import java.util.LinkedHashMap;
import java.util.Map;

@RestController
public class StockController {

    private final JdbcTemplate jdbc;

    public StockController(JdbcTemplate jdbc) {
        this.jdbc = jdbc;
    }

    @GetMapping("/api/stock/{id}")
    public Map<String, Object> stock(@PathVariable int id) {
        jdbc.update("update stock set remaining = remaining - 1 where id = ?", id);
        Integer remaining = jdbc.queryForObject("select remaining from stock where id = ?", Integer.class, id);
        Map<String, Object> r = new LinkedHashMap<>();
        r.put("id", id);
        r.put("remaining", remaining == null ? -1 : remaining);
        return r;
    }

    @GetMapping("/api/health")
    public Map<String, Object> health() {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("ok", true);
        return m;
    }
}
