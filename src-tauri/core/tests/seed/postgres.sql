CREATE SCHEMA sales;
CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE TYPE mood AS ENUM ('sad', 'o''k', 'happy');
CREATE SEQUENCE sales.invoice_no START WITH 100 INCREMENT BY 5 CYCLE MAXVALUE 100000;
CREATE FUNCTION sales.next_invoice() RETURNS text LANGUAGE plpgsql AS $fn$ BEGIN RETURN 'INV;' || nextval('sales.invoice_no'); END; $fn$;
CREATE TABLE customers (
  id serial PRIMARY KEY,
  uid uuid NOT NULL DEFAULT gen_random_uuid(),
  name varchar(100) NOT NULL DEFAULT 'it''s',
  big bigint,
  amount numeric(20,4) NOT NULL DEFAULT 0,
  ratio double precision,
  f4 real,
  active boolean NOT NULL DEFAULT true,
  birthday date,
  created_at timestamptz NOT NULL DEFAULT now(),
  local_ts timestamp(3),
  span interval,
  meta jsonb,
  raw json,
  tags text[],
  nums int[] DEFAULT '{1,2}',
  m mood DEFAULT 'happy',
  photo bytea,
  ip inet,
  pos point,
  double_amount numeric GENERATED ALWAYS AS (amount * 2) STORED,
  CONSTRAINT amount_ok CHECK (amount > -1000000)
);
COMMENT ON TABLE customers IS 'ลูกค้า; ''quoted''';
COMMENT ON COLUMN customers.name IS 'ชื่อ';
CREATE UNIQUE INDEX customers_lower_name ON customers (lower(name));
CREATE INDEX customers_tags ON customers USING gin (tags);
CREATE TABLE sales.orders (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  customer_id int NOT NULL REFERENCES customers (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
  invoice text NOT NULL DEFAULT sales.next_invoice(),
  note text COLLATE "C"
);
CREATE TABLE sales."Order Items" (order_id bigint REFERENCES sales.orders, "Line No" int, sku text, PRIMARY KEY (order_id, "Line No"));
CREATE TABLE events (id bigint NOT NULL, at date NOT NULL, body text, PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
CREATE TABLE events_2025 PARTITION OF events FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
CREATE TABLE events_2026 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01') PARTITION BY RANGE (at);
CREATE TABLE events_2026h1 PARTITION OF events_2026 FOR VALUES FROM ('2026-01-01') TO ('2026-07-01');
CREATE INDEX events_body ON events (body);
CREATE TABLE audit (msg text);
CREATE FUNCTION log_order() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO public.audit VALUES ('order;' || NEW.id); RETURN NEW; END; $$;
CREATE FUNCTION customer_label(c customers) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT c.name || '!' $$;
INSERT INTO customers (uid,name,big,amount,ratio,f4,active,birthday,created_at,local_ts,span,meta,raw,tags,nums,m,photo,ip,pos) VALUES
 ('00000000-0000-0000-0000-000000000001','สมชาย ใจดี',9223372036854775807,1234.56,1.5,1.1,true,'1990-02-28','2026-01-02 03:04:05.123456+07','2026-01-02 03:04:05.123','1 day 02:03:04','{"a": [1, 2.5, "ก"], "b": null}','{"z":1, "a":2}','{a,"b c","q\"x",NULL}','{{1,2},{3,4}}','o''k','\x00ff275c','10.0.0.1/24','(1.5,2)'),
 ('00000000-0000-0000-0000-000000000002',E'O''Brien \\ "q"\n2nd',NULL,0,'NaN',NULL,false,NULL,'2026-01-02 00:00:00+00',NULL,NULL,NULL,NULL,'{}',NULL,NULL,'',NULL,NULL),
 ('00000000-0000-0000-0000-000000000003','😀 $$;--',5,-1.0001,1e-10,3.4e38,true,'0044-03-15 BC','infinity',NULL,'-1 mon','"text"','[]',NULL,'{}','sad',NULL,'::1',NULL);
INSERT INTO sales.orders (customer_id, note) VALUES (1,'first'),(1,NULL),(3,'x');
INSERT INTO sales."Order Items" VALUES (1,1,'A'),(1,2,'B'),(2,1,'C');
INSERT INTO events VALUES (1,'2025-05-05','old'),(2,'2026-02-02','new');
CREATE TRIGGER trg_orders AFTER INSERT ON sales.orders FOR EACH ROW EXECUTE FUNCTION log_order();
CREATE VIEW z_base AS SELECT id, name FROM customers;
CREATE VIEW a_over AS SELECT id FROM z_base WHERE id > 1;
CREATE MATERIALIZED VIEW mv AS SELECT count(*) AS n FROM customers;
CREATE UNIQUE INDEX mv_n ON mv (n);
COMMENT ON MATERIALIZED VIEW mv IS 'mat';
