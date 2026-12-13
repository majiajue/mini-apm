package fixture;

import java.sql.DriverManager;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.boot.autoconfigure.jdbc.DataSourceAutoConfiguration;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.RestController;

/** Local HTTP worker for check-database-links.py. Only the test's routes are allowed. */
@SpringBootApplication(exclude = DataSourceAutoConfiguration.class)
@RestController
public class DatabaseClient {
    public static void main(String[] args) {
        SpringApplication.run(DatabaseClient.class, args);
    }

    @GetMapping("/ready")
    public String ready() {
        return "ready";
    }

    @GetMapping("/hold/{route}")
    public String hold(@PathVariable("route") String route) throws Exception {
        if (!route.equals("orders") && !route.equals("mysql")) throw new IllegalArgumentException();
        boolean mysql = route.equals("mysql");
        try (var connection = DriverManager.getConnection(System.getenv("URL_" + route),
                mysql ? "root" : "postgres", System.getenv("DB_PASSWORD"));
             var statement = connection.createStatement()) {
            statement.execute(mysql ? "select sleep(6)" : "select pg_sleep(6)");
        }
        return "ok";
    }

    @GetMapping("/query/{route}")
    public String query(@PathVariable("route") String route) throws Exception {
        String url = switch (route) {
            case "orders", "archive", "unmapped", "ambiguous", "mysql" -> System.getenv("URL_" + route);
            default -> throw new IllegalArgumentException();
        };
        boolean mysql = route.equals("mysql");
        String delay = mysql ? "sleep" : "pg_sleep";
        try (var connection = DriverManager.getConnection(url, mysql ? "root" : "postgres", System.getenv("DB_PASSWORD"));
             var prepared = connection.prepareStatement("select " + delay + "(?), ?");
             var statement = connection.createStatement()) {
            for (int i = 0; i < (route.equals("orders") ? 26 : 2); i++) {
                prepared.setDouble(1, i == 0 ? 0.1 : 0.001);
                prepared.setString(2, "private_bind_marker_" + i);
                try (var rs = prepared.executeQuery()) {
                    if (!rs.next() || !rs.getString(2).equals("private_bind_marker_" + i)) throw new AssertionError();
                }
            }
            try (var rs = statement.executeQuery("select 41 + 1")) {
                if (!rs.next() || rs.getInt(1) != 42) throw new AssertionError();
            }
        }
        return "ok";
    }
}
