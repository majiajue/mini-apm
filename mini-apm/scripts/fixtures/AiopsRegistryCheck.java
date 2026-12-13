import java.nio.file.Path;
import java.sql.DriverManager;
import java.sql.Statement;

// Two disposable database instances in one process. No database files or tenant data.
class AiopsRegistryCheck {
    private static String scalar(Statement sql, String query) throws Exception {
        try (var result = sql.executeQuery(query)) {
            if (!result.next()) throw new AssertionError("Missing result");
            return result.getString(1);
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 1) throw new IllegalArgumentException("Usage: AiopsRegistryCheck CACHE_DIR");
        String cache = Path.of(args[0]).toRealPath().toString().replace("'", "''");
        try (var first = DriverManager.getConnection("jdbc:duckdb:");
             var second = DriverManager.getConnection("jdbc:duckdb:");
             var a = first.createStatement(); var b = second.createStatement()) {
            for (var sql : new Statement[]{a, b}) {
                sql.execute("SET threads=1; SET memory_limit='64MB'");
                sql.execute("SET extension_directory='" + cache + "'");
                sql.execute("SET autoinstall_known_extensions=false; LOAD ml; SET enable_external_access=false");
            }
            String count = "SELECT count(*) FROM ml_list_models()";
            System.out.println("Initial models in B = " + scalar(b, count));
            a.execute("CREATE TABLE only_a AS SELECT 1");
            scalar(a, "SELECT ml_train_model('only_a','linear_regression','[10,20,30]','[[1],[2],[3]]','{}')");
            String tables = "SELECT count(*) FROM duckdb_tables() WHERE table_name='only_a'";
            if (!"1".equals(scalar(a, tables)) || !"0".equals(scalar(b, tables))) {
                throw new AssertionError("Expected separate in-memory databases");
            }
            String visible = scalar(b, count);
            System.out.println("After training in A, models in B = " + visible);
            if (!visible.equals("0")) {
                System.out.println("B prediction from A model = " +
                        scalar(b, "SELECT ml_predict_batch_value('only_a','[[2.5]]')"));
            }
        }
    }
}
