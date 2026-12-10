CREATE TABLE IF NOT EXISTS orders (id INT PRIMARY KEY, item VARCHAR(64), stock_id INT);
MERGE INTO orders KEY(id) VALUES (1, 'keyboard', 1);
MERGE INTO orders KEY(id) VALUES (2, 'mouse', 2);
MERGE INTO orders KEY(id) VALUES (3, 'monitor', 3);
