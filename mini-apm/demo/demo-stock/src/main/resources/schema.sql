CREATE TABLE IF NOT EXISTS stock (id INT PRIMARY KEY, name VARCHAR(64), remaining INT);
MERGE INTO stock KEY(id) VALUES (1, 'keyboard', 1000);
MERGE INTO stock KEY(id) VALUES (2, 'mouse', 1000);
MERGE INTO stock KEY(id) VALUES (3, 'monitor', 1000);
