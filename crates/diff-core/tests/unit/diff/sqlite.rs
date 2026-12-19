//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn database(statements: &[&str]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite");
    let connection = Connection::open(&path).unwrap();
    for statement in statements {
        connection.execute_batch(statement).unwrap();
    }
    drop(connection);
    std::fs::read(path).unwrap()
}

#[test]
fn extracts_schema_columns_and_rows() {
    let bytes = database(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, age INTEGER, photo BLOB)",
        "INSERT INTO users VALUES (1, 'alice', 30, x'00ff')",
        "CREATE INDEX idx_users_name ON users(name)",
    ]);
    let value = parse_sqlite(&bytes).unwrap();
    assert_eq!(value["tables"]["users"]["columns"][0], "id");
    assert_eq!(value["tables"]["users"]["rows"][0][1], "alice");
    assert_eq!(value["tables"]["users"]["rows"][0][2], 30);
    assert_eq!(value["tables"]["users"]["rows"][0][3]["$size"], 2);
    assert_eq!(value["schema"][0]["type"], "index");
    assert!(value["schema"].as_array().unwrap().iter().any(|entry| {
        entry["name"] == "users" && entry["sql"].as_str().unwrap().contains("CREATE TABLE")
    }));
}

#[test]
fn rejects_non_database_bytes() {
    assert!(parse_sqlite(b"not a sqlite database").is_err());
}

#[test]
fn normalizes_schema_formatting_comments_and_keyword_case() {
    let left = database(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT DEFAULT 'Alice', age INT CHECK(age >= 0))",
        "CREATE INDEX idx_users_age ON users(age) WHERE age >= 18",
        "CREATE TABLE logs (msg TEXT)",
        "CREATE TRIGGER trg_users AFTER INSERT ON users BEGIN INSERT INTO logs(msg) VALUES (new.name || '!'); END",
    ]);
    let right = database(&[
        "create table users (\n  id integer primary key, -- identifier\n  name text default 'Alice',\n  age int check ( age >= 0 )\n)",
        "CREATE   INDEX idx_users_age ON users ( age ) WHERE age>=18 /* partial */",
        "CREATE TABLE logs(msg TEXT)",
        "create trigger trg_users after insert on users begin insert into logs ( msg ) values ( new.name || '!' ) ; end",
    ]);
    assert_eq!(parse_sqlite(&left).unwrap(), parse_sqlite(&right).unwrap());

    let different_literal = database(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT DEFAULT 'alice', age INT CHECK(age >= 0))",
        "CREATE INDEX idx_users_age ON users(age) WHERE age >= 18",
        "CREATE TABLE logs (msg TEXT)",
        "CREATE TRIGGER trg_users AFTER INSERT ON users BEGIN INSERT INTO logs(msg) VALUES (new.name || '!'); END",
    ]);
    assert_ne!(
        parse_sqlite(&left).unwrap()["schema"],
        parse_sqlite(&different_literal).unwrap()["schema"]
    );
}

#[test]
fn detects_partial_expression_index_and_trigger_changes() {
    let base = database(&[
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL, active INTEGER)",
        "CREATE INDEX idx_active_name ON items(lower(name)) WHERE active = 1",
        "CREATE TRIGGER trg_items AFTER UPDATE ON items BEGIN UPDATE items SET price = new.price WHERE id = new.id; END",
    ]);
    let changed_where = database(&[
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL, active INTEGER)",
        "CREATE INDEX idx_active_name ON items(lower(name)) WHERE active = 0",
        "CREATE TRIGGER trg_items AFTER UPDATE ON items BEGIN UPDATE items SET price = new.price WHERE id = new.id; END",
    ]);
    let changed_expression = database(&[
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL, active INTEGER)",
        "CREATE INDEX idx_active_name ON items(lower(trim(name))) WHERE active = 1",
        "CREATE TRIGGER trg_items AFTER UPDATE ON items BEGIN UPDATE items SET price = new.price WHERE id = new.id; END",
    ]);
    let changed_trigger = database(&[
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL, active INTEGER)",
        "CREATE INDEX idx_active_name ON items(lower(name)) WHERE active = 1",
        "CREATE TRIGGER trg_items AFTER UPDATE ON items BEGIN UPDATE items SET price = new.price + 1 WHERE id = new.id; END",
    ]);

    let base_value = parse_sqlite(&base).unwrap();
    for changed in [changed_where, changed_expression, changed_trigger] {
        let changed_value = parse_sqlite(&changed).unwrap();
        assert_ne!(base_value["schema"], changed_value["schema"]);
    }
    let entries = base_value["schema"].as_array().unwrap();
    let index = entries
        .iter()
        .find(|entry| entry["name"] == "idx_active_name")
        .unwrap();
    assert!(index["sql"].as_str().unwrap().contains("LOWER ( NAME )"));
    assert!(index["sql"].as_str().unwrap().contains("WHERE ACTIVE = 1"));
    let trigger = entries
        .iter()
        .find(|entry| entry["name"] == "trg_items")
        .unwrap();
    assert!(
        trigger["sql"]
            .as_str()
            .unwrap()
            .starts_with("CREATE TRIGGER")
    );
}

#[test]
fn extracts_column_details_foreign_keys_and_table_options() {
    let bytes = database(&[
        "CREATE TABLE parents (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE) STRICT",
        "INSERT INTO parents VALUES (10, 'p10')",
        "CREATE TABLE children (\
            a INTEGER, \
            b INTEGER, \
            parent_id INTEGER NOT NULL REFERENCES parents(id) ON DELETE CASCADE ON UPDATE CASCADE, \
            total INTEGER GENERATED ALWAYS AS (a + b) STORED, \
            label TEXT DEFAULT 'none' NOT NULL, \
            PRIMARY KEY (a, b)\
         ) WITHOUT ROWID, STRICT",
        "INSERT INTO children (a, b, parent_id, label) VALUES (2, 3, 10, 'second'), (1, 2, 10, 'first')",
        "CREATE TABLE grandchild (\
            id INTEGER PRIMARY KEY, \
            ca INTEGER, \
            cb INTEGER, \
            FOREIGN KEY (ca, cb) REFERENCES children(a, b) ON DELETE CASCADE\
         )",
        "CREATE TABLE metrics (\
            id INTEGER PRIMARY KEY, \
            value INTEGER NOT NULL, \
            doubled INTEGER GENERATED ALWAYS AS (value * 2) VIRTUAL, \
            tripled INTEGER GENERATED ALWAYS AS (value * 3) STORED\
         )",
        "CREATE TABLE auto (id INTEGER PRIMARY KEY AUTOINCREMENT, payload TEXT DEFAULT 'x')",
    ]);
    let value = parse_sqlite(&bytes).unwrap();

    let parents = &value["tables"]["parents"];
    assert_eq!(parents["strict"], true);
    assert_eq!(parents["without_rowid"], false);

    let children = &value["tables"]["children"];
    assert_eq!(children["strict"], true);
    assert_eq!(children["without_rowid"], true);
    let details = children["column_details"].as_array().unwrap();
    let a = details.iter().find(|column| column["name"] == "a").unwrap();
    assert_eq!(a["primary_key"], 1);
    assert_eq!(a["type"], "INTEGER");
    let b = details.iter().find(|column| column["name"] == "b").unwrap();
    assert_eq!(b["primary_key"], 2);
    let total = details
        .iter()
        .find(|column| column["name"] == "total")
        .unwrap();
    assert_eq!(total["hidden"], "generated_stored");
    assert_eq!(total["type"], "INTEGER");
    let label = details
        .iter()
        .find(|column| column["name"] == "label")
        .unwrap();
    assert_eq!(label["not_null"], true);
    assert_eq!(label["default"], "'none'");
    assert_eq!(label["hidden"], "normal");

    let foreign_keys = children["foreign_keys"].as_array().unwrap();
    assert_eq!(foreign_keys.len(), 1);
    assert_eq!(foreign_keys[0]["columns"], json!(["parent_id"]));
    assert_eq!(foreign_keys[0]["references_table"], "parents");
    assert_eq!(foreign_keys[0]["references_columns"], json!(["id"]));
    assert_eq!(foreign_keys[0]["on_update"], "CASCADE");
    assert_eq!(foreign_keys[0]["on_delete"], "CASCADE");
    assert_eq!(foreign_keys[0]["match"], "NONE");

    assert_eq!(
        children["rows"],
        json!([[1, 2, 10, 3, "first"], [2, 3, 10, 5, "second"]])
    );

    let grandchild_fk = &value["tables"]["grandchild"]["foreign_keys"][0];
    assert_eq!(grandchild_fk["columns"], json!(["ca", "cb"]));
    assert_eq!(grandchild_fk["references_table"], "children");
    assert_eq!(grandchild_fk["references_columns"], json!(["a", "b"]));
    assert_eq!(grandchild_fk["on_delete"], "CASCADE");
    assert_eq!(grandchild_fk["on_update"], "NO ACTION");

    let metrics = &value["tables"]["metrics"];
    let metrics_details = metrics["column_details"].as_array().unwrap();
    let doubled = metrics_details
        .iter()
        .find(|column| column["name"] == "doubled")
        .unwrap();
    assert_eq!(doubled["hidden"], "generated_virtual");
    let tripled = metrics_details
        .iter()
        .find(|column| column["name"] == "tripled")
        .unwrap();
    assert_eq!(tripled["hidden"], "generated_stored");

    let auto_details = value["tables"]["auto"]["column_details"]
        .as_array()
        .unwrap();
    let auto_id = auto_details
        .iter()
        .find(|column| column["name"] == "id")
        .unwrap();
    assert_eq!(auto_id["primary_key"], 1);
    let auto_payload = auto_details
        .iter()
        .find(|column| column["name"] == "payload")
        .unwrap();
    assert_eq!(auto_payload["default"], "'x'");
    assert!(value["schema"].as_array().unwrap().iter().any(|entry| {
        entry["name"] == "auto"
            && entry["type"] == "table"
            && entry["sql"].as_str().unwrap().contains("AUTOINCREMENT")
    }));
}

#[test]
fn extracts_views_with_columns_and_rows() {
    let bytes = database(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, active INTEGER)",
        "INSERT INTO users VALUES (3, 'carol', 1), (1, 'alice', 0), (2, 'bob', 1)",
        "CREATE VIEW active_users AS SELECT id, name FROM users WHERE active = 1",
        "CREATE VIEW user_counts AS SELECT COUNT(*) AS total FROM users",
    ]);
    let value = parse_sqlite(&bytes).unwrap();
    assert_eq!(
        value["views"]["active_users"]["columns"],
        json!(["id", "name"])
    );
    assert_eq!(
        value["views"]["active_users"]["rows"],
        json!([[2, "bob"], [3, "carol"]])
    );
    assert_eq!(value["views"]["active_users"]["truncated"], false);
    assert_eq!(value["views"]["user_counts"]["rows"], json!([[3]]));
    assert!(value["views"].get("users").is_none());
    assert_eq!(
        value["tables"]["users"]["rows"],
        json!([[1, "alice", 0], [2, "bob", 1], [3, "carol", 1]])
    );

    let changed = database(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, active INTEGER)",
        "INSERT INTO users VALUES (3, 'carol', 1), (1, 'alice', 0), (2, 'bob', 1)",
        "CREATE VIEW active_users AS SELECT id, name FROM users WHERE active = 0",
        "CREATE VIEW user_counts AS SELECT COUNT(*) AS total FROM users",
    ]);
    let changed_value = parse_sqlite(&changed).unwrap();
    assert_ne!(value["schema"], changed_value["schema"]);
    assert_ne!(value["views"], changed_value["views"]);
}

#[test]
fn orders_rows_deterministically_by_primary_key_and_values() {
    let left = database(&[
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)",
        "INSERT INTO notes VALUES (3, 'c'), (1, 'a'), (2, 'b')",
        "CREATE TABLE logs (level TEXT, message TEXT)",
        "INSERT INTO logs VALUES ('warn', 'z'), ('info', 'a'), ('error', 'm')",
        "CREATE TABLE items (label TEXT, id INTEGER PRIMARY KEY)",
        "INSERT INTO items VALUES ('a', 2), ('z', 1)",
    ]);
    let right = database(&[
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)",
        "INSERT INTO notes VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        "CREATE TABLE logs (level TEXT, message TEXT)",
        "INSERT INTO logs VALUES ('error', 'm'), ('info', 'a'), ('warn', 'z')",
        "CREATE TABLE items (label TEXT, id INTEGER PRIMARY KEY)",
        "INSERT INTO items VALUES ('z', 1), ('a', 2)",
    ]);
    assert_eq!(parse_sqlite(&left).unwrap(), parse_sqlite(&right).unwrap());

    let value = parse_sqlite(&left).unwrap();
    assert_eq!(
        value["tables"]["notes"]["rows"],
        json!([[1, "a"], [2, "b"], [3, "c"]])
    );
    assert_eq!(
        value["tables"]["logs"]["rows"],
        json!([["error", "m"], ["info", "a"], ["warn", "z"]])
    );
    assert_eq!(
        value["tables"]["items"]["rows"],
        json!([["z", 1], ["a", 2]])
    );
}

#[test]
fn truncates_large_tables_deterministically() {
    let ascending = database(&[
        "CREATE TABLE big (id INTEGER PRIMARY KEY, label TEXT)",
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < 10005) \
         INSERT INTO big SELECT x, 'v' || x FROM seq",
    ]);
    let descending = database(&[
        "CREATE TABLE big (id INTEGER PRIMARY KEY, label TEXT)",
        "WITH RECURSIVE seq(x) AS (SELECT 10005 UNION ALL SELECT x - 1 FROM seq WHERE x > 1) \
         INSERT INTO big SELECT x, 'v' || x FROM seq",
    ]);
    let ascending_value = parse_sqlite(&ascending).unwrap();
    let descending_value = parse_sqlite(&descending).unwrap();
    assert_eq!(ascending_value, descending_value);

    let table = &ascending_value["tables"]["big"];
    assert_eq!(table["truncated"], true);
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), MAX_ROWS_PER_TABLE);
    assert_eq!(rows.first().unwrap()[0], 1);
    assert_eq!(rows.last().unwrap()[0], 10_000);
}

#[test]
fn distinguishes_non_finite_reals_and_invalid_text() {
    let bytes = database(&[
        "CREATE TABLE samples (id INTEGER PRIMARY KEY, value)",
        "INSERT INTO samples VALUES \
         (1, 9e999), \
         (2, -9e999), \
         (3, NULL), \
         (4, CAST(x'ff' AS TEXT)), \
         (5, 'ff')",
    ]);
    let value = parse_sqlite(&bytes).unwrap();
    let rows = value["tables"]["samples"]["rows"].as_array().unwrap();
    assert_eq!(rows[0][1], json!({ "$float": "inf" }));
    assert_eq!(rows[1][1], json!({ "$float": "-inf" }));
    assert_eq!(rows[2][1], Value::Null);
    assert_eq!(rows[3][1], json!({ "$text_hex": "ff", "$size": 1 }));
    assert_eq!(rows[4][1], "ff");
}
