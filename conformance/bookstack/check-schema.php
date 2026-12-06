<?php
// Compare ordered columns and index/foreign-key shapes on isolated databases.
declare(strict_types=1);

function snapshot(PDO $pdo, string $prefix): array
{
    $queries = [
        'columns' => 'SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE,
                             COLUMN_DEFAULT, COLLATION_NAME, EXTRA
                      FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()
                      ORDER BY TABLE_NAME, ORDINAL_POSITION',
        'tables' => 'SELECT TABLE_NAME, ENGINE, TABLE_COLLATION FROM information_schema.TABLES
                     WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = "BASE TABLE" ORDER BY TABLE_NAME',
        'indexes' => 'SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, INDEX_TYPE, COLUMN_NAME, SUB_PART, COLLATION
                      FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE()
                      ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX',
        'foreign_keys' => 'SELECT k.TABLE_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME,
                                  r.UPDATE_RULE, r.DELETE_RULE
                           FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                             ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
                           WHERE k.TABLE_SCHEMA = DATABASE() AND k.REFERENCED_TABLE_NAME IS NOT NULL
                           ORDER BY k.TABLE_NAME, k.ORDINAL_POSITION',
    ];
    $result = [];
    foreach ($queries as $name => $query) {
        $indexes = [];
        foreach ($pdo->query($query)->fetchAll(PDO::FETCH_ASSOC) as $row) {
            $row['TABLE_NAME'] = substr($row['TABLE_NAME'], strlen($prefix));
            if (isset($row['REFERENCED_TABLE_NAME'])) {
                $row['REFERENCED_TABLE_NAME'] = substr($row['REFERENCED_TABLE_NAME'], strlen($prefix));
            }
            if ($name === 'indexes') {
                $index = $row['INDEX_NAME'];
                unset($row['INDEX_NAME']);
                $indexes[$row['TABLE_NAME']][$index][] = $row;
            } else {
                $result[$name][] = $row;
            }
        }
        foreach ($indexes as $table => $keys) {
            // Generated index names differ on prefixed installs. Preserve order
            // within each index, and preserve whether the index is a primary key.
            $shapes = [];
            foreach ($keys as $index => $columns) {
                $shapes[] = json_encode([$index === 'PRIMARY', $columns], JSON_THROW_ON_ERROR);
            }
            sort($shapes);
            $result[$name][$table] = $shapes;
        }
    }
    usort($result['foreign_keys'], static fn ($a, $b) => $a <=> $b);
    return $result;
}

if (basename($_SERVER['SCRIPT_FILENAME']) === basename(__FILE__)) {
    $host = getenv('DB_HOST');
    $oracle = new PDO("mysql:host=$host;dbname=bookstack;charset=utf8mb4", 'oracle', 'fixture-oracle');
    $candidate = new PDO("mysql:host=$host;dbname=oxshelf;charset=utf8mb4", 'candidate', 'fixture-candidate');
    $expected = snapshot($oracle, '');
    $actual = snapshot($candidate, 'ox_');
    foreach ($expected as $section => $rows) {
        if ($actual[$section] !== $rows) {
            fwrite(STDERR, "Schema mismatch in $section\n");
            $a = array_map(json_encode(...), $rows);
            $b = array_map(json_encode(...), $actual[$section]);
            fwrite(STDERR, "BookStack only:\n" . implode("\n", array_diff($a, $b)) . "\n");
            fwrite(STDERR, "OxShelf only:\n" . implode("\n", array_diff($b, $a)) . "\n");
            exit(1);
        }
    }
    echo "Schema matches the BookStack fixture.\n";
}
