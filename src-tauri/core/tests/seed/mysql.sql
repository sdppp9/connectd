SET NAMES utf8mb4;
CREATE TABLE customers (
  id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
  name VARCHAR(100) NOT NULL DEFAULT 'it''s "new"' COMMENT 'ชื่อลูกค้า',
  email VARCHAR(190) NULL,
  big BIGINT UNSIGNED NULL,
  amount DECIMAL(20,4) NOT NULL DEFAULT 0.0000,
  ratio DOUBLE NULL,
  active BIT(1) NOT NULL DEFAULT b'1',
  birthday DATE NULL,
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  meta JSON NULL,
  kind ENUM('retail','whole sale') NOT NULL DEFAULT 'retail',
  photo BLOB NULL,
  code BINARY(4) NULL,
  place POINT NULL,
  total2 DECIMAL(21,4) GENERATED ALWAYS AS (amount * 2) STORED,
  UNIQUE KEY uq_email (email(50)),
  KEY ix_name_kind (name, kind)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='ลูกค้า';
CREATE TABLE orders (
  id BIGINT NOT NULL PRIMARY KEY,
  customer_id INT UNSIGNED NOT NULL,
  note TEXT NULL,
  y YEAR NULL,
  t TIME NULL,
  CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE CASCADE ON UPDATE RESTRICT
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE order_items (
  order_id BIGINT NOT NULL,
  line INT NOT NULL,
  sku VARCHAR(20) NOT NULL,
  qty INT NOT NULL DEFAULT 1,
  PRIMARY KEY (order_id, line),
  CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES orders (id)
) ENGINE=InnoDB;
CREATE TABLE bin_keys (id BINARY(16) NOT NULL PRIMARY KEY, label VARCHAR(20) NOT NULL) ENGINE=InnoDB;
CREATE TABLE audit (msg VARCHAR(200)) ENGINE=InnoDB;
CREATE TABLE empty_one (id INT PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO customers (id,name,email,big,amount,ratio,active,birthday,created_at,meta,kind,photo,code,place) VALUES
 (1,'สมชาย ใจดี','a@example.com',18446744073709551615,1234.5600,1.5,b'1','1990-02-28','2026-01-02 03:04:05.123456','{"a": [1, 2.5, "ก"], "b": null}','retail',0x00FF27225C0A1A,0x01020304,ST_GeomFromText('POINT(1.5 2.5)')),
 (2,'O''Brien \\ "quoted"\n2nd line\ttab',NULL,9007199254740993,0,NULL,b'0',NULL,'2026-01-02 00:00:00.000000',NULL,'whole sale','',NULL,NULL),
 (3,'😀 emoji;--#','c@example.com',5,-1.0001,1e-10,b'1','2000-12-31','2026-06-30 23:59:59.999999','[]','retail',NULL,'ab',NULL);
INSERT INTO orders VALUES (9007199254740993,1,'big key',2026,'12:34:56'),(2,1,'',1999,'-01:00:00'),(3,3,NULL,NULL,NULL);
INSERT INTO order_items VALUES (2,1,'A-1',3),(2,2,'B-2',1),(3,1,'C-3',7);
INSERT INTO bin_keys VALUES (0x00112233445566778899aabbccddeeff,'one'),(0xffeeddccbbaa99887766554433221100,'two');
CREATE VIEW z_base AS SELECT id, name FROM customers;
CREATE VIEW a_over AS SELECT id FROM z_base WHERE id > 1;
DELIMITER ;;
CREATE FUNCTION add_tax(x DECIMAL(10,2)) RETURNS DECIMAL(10,2) DETERMINISTIC BEGIN DECLARE r DECIMAL(10,2); SET r = x * 1.07; RETURN r; END;;
CREATE PROCEDURE two_sets() BEGIN SELECT id, name FROM customers ORDER BY id; SELECT 'second' AS s; END;;
CREATE TRIGGER trg_orders AFTER INSERT ON orders FOR EACH ROW BEGIN INSERT INTO audit VALUES (CONCAT('order;', NEW.id)); END;;
DELIMITER ;
