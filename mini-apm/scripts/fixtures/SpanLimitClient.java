package fixture;

import java.sql.DriverManager;
import java.sql.SQLException;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.boot.autoconfigure.jdbc.DataSourceAutoConfiguration;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.RestController;

@SpringBootApplication(exclude = DataSourceAutoConfiguration.class)
@RestController
public class SpanLimitClient {
    public static void main(String[] args) {
        SpringApplication.run(SpanLimitClient.class, args);
    }

    @GetMapping("/ready")
    public String ready() {
        return "ready";
    }

    @GetMapping("/{mode}/{count}")
    public int run(@PathVariable("mode") String mode, @PathVariable("count") int count) throws SQLException {
        String sql = mode.equals("wide") ? "SELECT 1 /*" + "测🚀".repeat(80) + "*/" : "SELECT 1";
        int total = 0;
        try (var connection = DriverManager.getConnection("jdbc:h2:mem:budget");
             var stmt = connection.prepareStatement(sql)) {
            for (int i = 0; i < count; i++) {
                try (var rs = stmt.executeQuery()) {
                    if (rs.next()) total += rs.getInt(1);
                }
            }
        }
        if (mode.equals("fail")) throw new IllegalStateException("completed=" + total);
        return total;
    }
}
