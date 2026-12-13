import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;
import java.sql.Statement;
import java.util.Locale;

// Disposable DuckDB experiment. No Collector database, network listener or alert delivery.
class AiopsBaseline {
    private static String scalar(Statement sql, String query) throws Exception {
        try (var rows = sql.executeQuery(query)) {
            if (!rows.next()) throw new AssertionError("No result");
            return rows.getString(1);
        }
    }

    private static void train(Statement sql, String name, String features) throws Exception {
        // ml v0.2.3 takes targets before features. Order both arrays by the same minute.
        String trained = scalar(sql, """
            SELECT ml_train_model('%s', 'linear_regression',
                to_json(list(p95 ORDER BY minute))::VARCHAR,
                to_json(list(%s ORDER BY minute))::VARCHAR, '{}')
            FROM history
            """.formatted(name, features));
        if (!name.equals(trained)) throw new AssertionError("Unexpected model result");
        sql.execute("""
            INSERT INTO predictions
            WITH batch AS (
                SELECT ml_predict_batch_value('%s',
                    to_json(list(%s ORDER BY minute))::VARCHAR) AS scores
                FROM traffic WHERE minute >= 1440
            )
            SELECT '%s', 1440 + j.key::INT, j.value::DOUBLE
            FROM batch, json_each(scores) AS j
            """.formatted(name, features, name));
    }

    public static void main(String[] args) throws Exception {
        boolean ml = args.length > 0;
        if (args.length > 2 || (args.length == 2 && !"--install".equals(args[1]))) {
            throw new IllegalArgumentException("Usage: AiopsBaseline [CACHE_DIR [--install]]");
        }
        try (var db = DriverManager.getConnection("jdbc:duckdb:"); var sql = db.createStatement()) {
            sql.execute("SET threads=1; SET memory_limit='64MB'");
            System.out.println("DuckDB " + scalar(sql, "SELECT version()") + " " + scalar(sql, "PRAGMA platform"));
            if (ml) {
                Path cache = Files.createDirectories(Path.of(args[0])).toRealPath();
                sql.execute("SET extension_directory='" + cache.toString().replace("'", "''") + "'");
                if (args.length == 2) sql.execute("INSTALL ml FROM community");
                sql.execute("SET autoinstall_known_extensions=false; LOAD ml");
                System.out.println("ml " + scalar(sql,
                        "SELECT extension_version FROM duckdb_extensions() WHERE extension_name='ml' AND loaded"));
            }
            sql.execute("SET enable_external_access=false");
            for (boolean shifted : new boolean[]{false, true}) {
                System.out.println(shifted ? "shifted traffic" : "periodic traffic");
                evaluate(sql, ml, shifted);
            }
        }
    }

    // Two synthetic days. Change only the holdout load in the second experiment.
    // Labels are used exclusively to count errors after scoring.
    private static void evaluate(Statement sql, boolean ml, boolean shifted) throws Exception {
        sql.execute("""
            CREATE TEMP TABLE traffic AS
            WITH load AS (
                SELECT i AS minute,
                    CASE WHEN %s AND i>=2160
                        THEN 0.60 + 0.18*sin(i*2*pi()/480) + 0.05*cos(i*2*pi()/29)
                        ELSE 0.48 + 0.28*sin(i*2*pi()/720) + 0.07*cos(i*2*pi()/37) END AS x,
                    CASE WHEN i BETWEEN 2180 AND 2191 THEN 25
                         WHEN i BETWEEN 2500 AND 2511 THEN 50
                         WHEN i BETWEEN 2690 AND 2701 THEN 12 ELSE 0 END AS delay
                FROM range(2880) t(i)
            )
            SELECT minute, x, delay > 0 AS fault,
                20 + 13/(1-x) + 3*sin(minute*0.91) + 2*cos(minute*1.73) + delay AS p95
            FROM load;
            CREATE TEMP VIEW history AS SELECT minute, x, p95 FROM traffic WHERE minute < 1440;
            CREATE TEMP TABLE predictions (
                model VARCHAR, minute INTEGER, expected DOUBLE NOT NULL,
                PRIMARY KEY (model,minute), CHECK (minute BETWEEN 1440 AND 2879 AND isfinite(expected))
            );
            """.formatted(shifted));
        long start = System.nanoTime();
        sql.execute("""
            INSERT INTO predictions
            WITH fit AS (
                SELECT regr_slope(p95,x) AS slope, regr_intercept(p95,x) AS intercept FROM history
            )
            SELECT 'sql_linear', minute, intercept + slope*x FROM traffic, fit WHERE minute >= 1440
            UNION ALL
            SELECT 'fixed', minute, 0 FROM traffic WHERE minute >= 1440;
            INSERT INTO predictions
            WITH bins AS (
                SELECT floor(x*20) AS bucket, median(p95) AS typical FROM history GROUP BY bucket
            )
            SELECT 'sql_buckets', minute, typical FROM traffic JOIN bins ON floor(x*20)=bucket
            WHERE minute >= 1440;
            """);
        if (ml) {
            train(sql, "ml_linear", "[x]");
            train(sql, "ml_quadratic", "[x,x*x]");
            double diff = Double.parseDouble(scalar(sql, """
                SELECT max(abs(a.expected-b.expected)) FROM predictions a JOIN predictions b USING(minute)
                WHERE a.model='sql_linear' AND b.model='ml_linear'
                """));
            if (!(diff < 0.0001)) throw new AssertionError("SQL and ML linear predictions disagree");
        }
        // A fixed cut is the same rule with expected=0. Use only the preceding
        // 720 minutes to set each threshold, never the evaluation labels.
        try (var rows = sql.executeQuery("""
            WITH residuals AS (
                SELECT model, minute, fault, p95-expected AS excess
                FROM predictions JOIN traffic USING(minute)
            ), limits AS (
                SELECT model, quantile_cont(excess, 0.99) AS cutoff, count(*) AS calibration
                FROM residuals WHERE minute < 2160 GROUP BY model
            )
            SELECT model, calibration, count(*) AS tested, cutoff,
                countif(fault AND excess>cutoff) AS tp, countif(NOT fault AND excess>cutoff) AS fp,
                countif(fault AND excess<=cutoff) AS missed
            FROM residuals JOIN limits USING(model) WHERE minute >= 2160
            GROUP BY model, calibration, cutoff ORDER BY model
            """)) {
            int models = 0;
            System.out.println("model cutoff_ms TP FP FN");
            while (rows.next()) {
                int tp = rows.getInt("tp"), missed = rows.getInt("missed");
                if (rows.getInt("calibration") != 720 || rows.getInt("tested") != 720 || tp+missed != 36) {
                    throw new AssertionError("Incomplete windows");
                }
                System.out.printf(Locale.ROOT, "%s %.2f %d %d %d%n", rows.getString("model"),
                        rows.getDouble("cutoff"), tp, rows.getInt("fp"), missed);
                models++;
            }
            if (models != (ml ? 5 : 3)) throw new AssertionError("Missing model");
        }
        System.out.printf(Locale.ROOT, "fit + score + report %.1f ms%n", (System.nanoTime()-start)/1e6);
        sql.execute("DROP TABLE predictions; DROP VIEW history; DROP TABLE traffic");
    }
}
