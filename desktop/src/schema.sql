PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS accounts (
  id TEXT PRIMARY KEY, email TEXT NOT NULL, uid TEXT NOT NULL DEFAULT '',
  region TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS printers (
  id TEXT PRIMARY KEY, serial TEXT NOT NULL, name TEXT NOT NULL,
  model TEXT NOT NULL DEFAULT '', source TEXT NOT NULL DEFAULT 'lan', adapter TEXT NOT NULL DEFAULT 'bambu',
  account_id TEXT, host TEXT NOT NULL DEFAULT '', online INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'unknown', progress REAL NOT NULL DEFAULT 0,
  current_layer INTEGER NOT NULL DEFAULT 0, total_layers INTEGER NOT NULL DEFAULT 0,
  nozzle_temp REAL, nozzle_target REAL, bed_temp REAL, bed_target REAL,
  firmware TEXT NOT NULL DEFAULT '', firmware_control INTEGER NOT NULL DEFAULT 1,
  mqtt_connected INTEGER NOT NULL DEFAULT 0, last_seen TEXT, connection_error TEXT NOT NULL DEFAULT '',
  payload_json TEXT NOT NULL DEFAULT '{}', created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS account_printers (
  account_id TEXT NOT NULL, printer_id TEXT NOT NULL,
  PRIMARY KEY(account_id, printer_id)
);
CREATE TABLE IF NOT EXISTS library (
    kind TEXT NOT NULL, id TEXT NOT NULL, record TEXT NOT NULL, PRIMARY KEY(kind,id)
);
UPDATE printers SET mqtt_connected=0, online=0, firmware_control=0, state='等待连接';
UPDATE library SET record=json_set(record,'$.status','发送状态未知', '$.error','发送中服务中断，请先在设备上核对。')
WHERE kind='jobs' AND json_extract(record,'$.status')='发送中';
