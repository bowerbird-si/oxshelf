<?php
// Capture a fresh, unprefixed BookStack v26.09.3 database into the Rust fixtures.
// Run only against an isolated database created for this purpose.
declare(strict_types=1);

$out = $argv[1] ?? throw new InvalidArgumentException('Usage: capture-baseline.php OUTPUT_DIR');
$pdo = new PDO(
    'mysql:host=' . getenv('DB_HOST') . ';port=' . getenv('DB_PORT') . ';dbname=' . getenv('DB_DATABASE') . ';charset=utf8mb4',
    getenv('DB_USERNAME'),
    getenv('DB_PASSWORD'),
    [PDO::ATTR_ERRMODE => PDO::ERRMODE_EXCEPTION],
);
$tables = $pdo->query('SHOW FULL TABLES WHERE Table_type = "BASE TABLE"')->fetchAll(PDO::FETCH_COLUMN);
sort($tables);
// The two grant pivots reference roles, permissions and users.
$pivots = ['permission_role', 'role_user'];
$tables = [...array_diff($tables, $pivots), ...$pivots];
$ledger = $pdo->query('SELECT migration FROM migrations ORDER BY id')->fetchAll(PDO::FETCH_COLUMN);
if (count($tables) !== 41 || count($ledger) !== 103) {
    throw new RuntimeException('Expected 41 tables and 103 migrations on the pinned tag');
}
$upstreamVersion = getenv('KIT_UPSTREAM_VERSION') ?: 'v26.09.3';
$upstreamCommit = getenv('KIT_UPSTREAM_COMMIT') ?: 'bf680915b6dbaf93eee5234ec72dc33bc5abafbf';
$header = "-- Source: BookStack $upstreamVersion ($upstreamCommit), MIT. See NOTICE.\n";
$ddl = [];
foreach ($tables as $table) {
    $create = $pdo->query("SHOW CREATE TABLE `$table`")->fetch(PDO::FETCH_NUM)[1];
    $create = preg_replace('/^CREATE TABLE `/', 'CREATE TABLE IF NOT EXISTS `__PREFIX__', $create);
    $create = preg_replace('/ AUTO_INCREMENT=\d+/', '', $create);
    $create = preg_replace('/\b(REFERENCES|CONSTRAINT) `/', '$1 `__PREFIX__', $create);
    // MariaDB shows integer display widths that MySQL 8 omits. Keep tinyint(1).
    $create = preg_replace('/\b(bigint|int|smallint|mediumint)\(\d+\)/', '$1', $create);
    $ddl[] = $create;
}

$quoted = static fn ($value) => match (true) {
    is_int($value) => (string) $value,
    $value === null => 'NULL',
    default => $pdo->quote((string) $value),
};
$insert = [];
foreach ([
    'roles' => 'id',
    'role_permissions' => 'id',
    'permission_role' => 'permission_id, role_id',
    'users' => 'id',
    'role_user' => 'user_id, role_id',
    'settings' => 'setting_key',
] as $table => $order) {
    $rows = $pdo->query("SELECT * FROM `$table` ORDER BY $order")->fetchAll(PDO::FETCH_ASSOC);
    if (!$rows) {
        throw new RuntimeException("Expected seed rows in $table");
    }
    $columns = implode(', ', array_map(static fn ($column) => "`$column`", array_keys($rows[0])));
    $values = [];
    foreach ($rows as $row) {
        if ($table === 'users') {
            // Do not install the publicly known PHP default admin password.
            $row['password'] = '!';
            $row['email'] = $row['slug'] . '@example.test';
            $row['remember_token'] = null;
        }
        $parts = [];
        foreach ($row as $column => $value) {
            $parts[] = match (true) {
                $table === 'settings' && $row['setting_key'] === 'instance-id' && $column === 'value' => 'UUID()',
                $value !== null && in_array($column, ['created_at', 'updated_at'], true) => 'CURRENT_TIMESTAMP',
                default => $quoted($value),
            };
        }
        $values[] = '(' . implode(', ', $parts) . ')';
    }
    $insert[] = "INSERT INTO `__PREFIX__$table` ($columns) VALUES\n  " . implode(",\n  ", $values);
}

file_put_contents("$out/01-schema.sql", $header . implode(";\n\n", $ddl) . ";\n");
file_put_contents("$out/02-seed.sql", $header . implode(";\n\n", $insert) . ";\n");
file_put_contents("$out/bookstack-ledger.txt", implode("\n", $ledger) . "\n");
