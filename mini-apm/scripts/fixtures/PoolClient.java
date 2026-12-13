package fixture;

import com.zaxxer.hikari.HikariConfig;
import com.zaxxer.hikari.HikariDataSource;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executors;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.boot.autoconfigure.jdbc.DataSourceAutoConfiguration;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.RestController;

@SpringBootApplication(exclude = DataSourceAutoConfiguration.class)
@RestController
public class PoolClient {
    private final HikariDataSource orders = pool("orders");
    private final HikariDataSource stock = pool("stock");

    static HikariDataSource pool(String name) {
        HikariConfig config = new HikariConfig();
        config.setJdbcUrl("jdbc:h2:mem:" + name);
        config.setPoolName(name);
        config.setMaximumPoolSize(1);
        config.setConnectionTimeout(1200);
        return new HikariDataSource(config);
    }

    public static void main(String[] args) {
        SpringApplication.run(PoolClient.class, args);
    }

    @GetMapping("/ready")
    public String ready() {
        return "ready";
    }

    private static String query(HikariDataSource source) throws SQLException {
        try (Connection connection = source.getConnection();
             var stmt = connection.prepareStatement("select 1");
             var rs = stmt.executeQuery()) {
            return rs.next() ? rs.getString(1) : "empty";
        }
    }

    @GetMapping("/fast")
    public String fast() throws SQLException {
        return query(orders) + query(stock);
    }

    @GetMapping("/wait")
    public String delayed() throws Exception {
        try (Connection held = orders.getConnection()) {
            var release = CompletableFuture.runAsync(() -> {
                try {
                    Thread.sleep(350);
                    held.close();
                } catch (Exception error) {
                    throw new IllegalStateException(error);
                }
            });
            String result = query(orders);
            release.get();
            return result;
        }
    }

    @GetMapping("/timeout")
    public String timeout() throws SQLException {
        try (Connection held = orders.getConnection()) {
            return query(orders);
        }
    }

    @GetMapping("/burst")
    public String burst() {
        var workers = Executors.newFixedThreadPool(16);
        try {
            var tasks = new CompletableFuture<?>[16];
            for (int i = 0; i < tasks.length; i++) {
                tasks[i] = CompletableFuture.runAsync(() -> {
                    for (int j = 0; j < 2000; j++) {
                        try (Connection ignored = stock.getConnection()) {
                            // Exercise the acquisition counters outside a traced thread.
                        } catch (SQLException e) {
                            throw new IllegalStateException(e);
                        }
                    }
                }, workers);
            }
            CompletableFuture.allOf(tasks).join();
            return "ok";
        } finally {
            workers.shutdownNow();
        }
    }
}
