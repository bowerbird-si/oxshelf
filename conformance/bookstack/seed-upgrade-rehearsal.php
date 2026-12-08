<?php
// Seed a realistic BookStack v26.09.3 database and local_secure_restricted storage tree
// for the sequential PHP BookStack -> OxShelf upgrade rehearsal (ADR 0011 / T33).
declare(strict_types=1);

use BookStack\Access\Mfa\MfaValue;
use BookStack\Permissions\JointPermissionBuilder;
use BookStack\Permissions\PermissionsRepo;
use BookStack\References\ReferenceStore;
use BookStack\Search\SearchIndex;
use BookStack\Users\Models\Role;
use BookStack\Users\Models\User;
use Illuminate\Contracts\Console\Kernel;
use Illuminate\Support\Facades\DB;

chdir('/bookstack');
require 'vendor/autoload.php';

function makePngBytes(int $r, int $g, int $b): string
{
    $img = imagecreatetruecolor(32, 32);
    if ($img === false) {
        throw new RuntimeException('Failed to allocate GD image');
    }
    $color = imagecolorallocate($img, $r, $g, $b);
    imagefilledrectangle($img, 0, 0, 31, 31, $color);
    ob_start();
    imagepng($img);
    $bytes = ob_get_clean();
    imagedestroy($img);
    if (!is_string($bytes) || !str_starts_with($bytes, "\x89PNG\r\n\x1a\n")) {
        throw new RuntimeException('Failed to encode PNG bytes');
    }
    return $bytes;
}

function writeBinaryFile(string $path, string $bytes): void
{
    $dir = dirname($path);
    if (!is_dir($dir) && !mkdir($dir, 0775, true) && !is_dir($dir)) {
        throw new RuntimeException("Failed to create directory $dir");
    }
    if (file_put_contents($path, $bytes) === false) {
        throw new RuntimeException("Failed to write $path");
    }
}

try {
    $app = require 'bootstrap/app.php';
    $app->make(Kernel::class)->bootstrap();

    $prefix = DB::connection()->getTablePrefix();
    if ($prefix !== 'bs_') {
        throw new RuntimeException("Expected DB_TABLE_PREFIX=bs_, got '$prefix'");
    }
    $timezone = (string) config('app.timezone');
    if ($timezone !== 'Europe/Amsterdam') {
        throw new RuntimeException("Expected APP_TIMEZONE=Europe/Amsterdam, got '$timezone'");
    }
    $appUrl = rtrim((string) config('app.url'), '/');

    $tables = DB::select(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE'"
    );
    $prefixedCount = 0;
    foreach ($tables as $row) {
        $name = (string) ($row->table_name ?? $row->TABLE_NAME ?? '');
        if (str_starts_with($name, $prefix)) {
            $prefixedCount++;
        }
    }
    $migrationCount = DB::table('migrations')->count();
    if ($prefixedCount !== 41 || $migrationCount !== 103) {
        throw new RuntimeException(
            "Unexpected BookStack baseline: tables=$prefixedCount (expected 41), migrations=$migrationCount (expected 103)"
        );
    }

    // Enable public viewing so unauthenticated guests resolve to BookStack's `public` user
    // and receive 200 on public page 1's image and 404 on private page 2's restricted image.
    setting()->put('app-public', 'true');
    setting()->put('app-name', 'Rehearsal Wiki');

    $now = (new DateTimeImmutable('now', new DateTimeZone('UTC')))->format('Y-m-d H:i:s');
    $amsterdam = new DateTimeZone('Europe/Amsterdam');
    $todayAmsterdam = (new DateTimeImmutable('now', $amsterdam))->format('Y-m-d');
    $tomorrowAmsterdam = (new DateTimeImmutable('now', $amsterdam))->modify('+1 day')->format('Y-m-d');

    $adminPass = 'rehearsal-admin-pass';
    $memberPass = 'rehearsal-member-pass';
    $viewerPass = 'rehearsal-viewer-pass';

    // Update default seeded admin (id=1) with real PHP $2y$ bcrypt hash.
    $admin = User::query()->findOrFail(1);
    $admin->forceFill([
        'name' => 'Rehearsal Admin',
        'email' => 'admin@rehearsal.test',
        'slug' => 'rehearsal-admin',
        'password' => password_hash($adminPass, PASSWORD_BCRYPT, ['cost' => 4]),
        'email_confirmed' => true,
    ])->save();

    $adminRole = Role::getSystemRole('admin');
    $publicRole = Role::getSystemRole('public');
    $viewerRole = Role::getRole('Viewer');

    // Ensure Public role can view public wiki entities (while restricted book 2 blocks it).
    $viewAllPermIds = DB::table('role_permissions')
        ->whereIn('name', ['bookshelf-view-all', 'book-view-all', 'chapter-view-all', 'page-view-all'])
        ->pluck('id')
        ->all();
    foreach ($viewAllPermIds as $permId) {
        DB::table('permission_role')->insertOrIgnore([
            'role_id' => $publicRole->id,
            'permission_id' => $permId,
        ]);
    }

    // Custom editor role holding `access-api` so upgrade seeds `access-mcp` onto Admin + Editor.
    $permsRepo = app(PermissionsRepo::class);
    $editorRole = $permsRepo->saveNewRole([
        'display_name' => 'Rehearsal Editor',
        'description' => 'Custom role with API access for upgrade rehearsal',
        'permissions' => [
            'access-api',
            'bookshelf-view-all',
            'book-view-all',
            'chapter-view-all',
            'page-view-all',
            'page-create-all',
            'page-update-all',
            'comment-create-all',
            'image-create-all',
            'attachment-create-all',
        ],
    ]);

    $member = (new User())->forceFill([
        'name' => 'Rehearsal Member',
        'email' => 'member@rehearsal.test',
        'slug' => 'rehearsal-member',
        'password' => password_hash($memberPass, PASSWORD_BCRYPT, ['cost' => 4]),
        'email_confirmed' => true,
    ]);
    $member->save();
    $member->attachRole($editorRole);

    $viewer = (new User())->forceFill([
        'name' => 'Restricted Viewer',
        'email' => 'viewer@rehearsal.test',
        'slug' => 'restricted-viewer',
        'password' => password_hash($viewerPass, PASSWORD_BCRYPT, ['cost' => 4]),
        'email_confirmed' => true,
    ]);
    $viewer->save();
    $viewer->attachRole($viewerRole);

    // Seed legacy API tokens testing Europe/Amsterdam expiry boundaries.
    $activeTokenId = 'rehearsaltokenactive000000000001';
    $activeTokenSecret = 'rehearsalsecretactive00000000001';
    $expiredTokenId = 'rehearsaltokenexpired00000000002';
    $expiredTokenSecret = 'rehearsalsecretexpired0000000002';

    DB::table('api_tokens')->insert([
        [
            'name' => 'Active Amsterdam Token',
            'token_id' => $activeTokenId,
            'secret' => password_hash($activeTokenSecret, PASSWORD_BCRYPT, ['cost' => 4]),
            'user_id' => $member->id,
            'expires_at' => $tomorrowAmsterdam,
            'created_at' => $now,
            'updated_at' => $now,
        ],
        [
            'name' => 'Boundary Expired Amsterdam Token',
            'token_id' => $expiredTokenId,
            'secret' => password_hash($expiredTokenSecret, PASSWORD_BCRYPT, ['cost' => 4]),
            'user_id' => $member->id,
            'expires_at' => $todayAmsterdam,
            'created_at' => $now,
            'updated_at' => $now,
        ],
    ]);

    // Seed real BookStack legacy Laravel Crypt::encrypt() MFA values (TOTP + backup codes).
    $totpSecret = 'JBSWY3DPEHPK3PXP';
    $backupCodes = [
        'abcde-12345',
        'fghij-67890',
        'klmno-abcde',
        'pqrst-54321',
        'uvwxy-09876',
        'zzzzz-11111',
    ];
    MfaValue::upsertWithValue($admin, MfaValue::METHOD_TOTP, $totpSecret);
    MfaValue::upsertWithValue(
        $member,
        MfaValue::METHOD_BACKUP_CODES,
        json_encode($backupCodes, JSON_THROW_ON_ERROR)
    );

    if (MfaValue::getValueForUser($admin, MfaValue::METHOD_TOTP) !== $totpSecret) {
        throw new RuntimeException('PHP BookStack failed to round-trip seeded TOTP secret');
    }
    if (MfaValue::getValueForUser($member, MfaValue::METHOD_BACKUP_CODES) !== json_encode($backupCodes)) {
        throw new RuntimeException('PHP BookStack failed to round-trip seeded backup codes');
    }

    // Seed overlapping numeric entity IDs (shelf 1, book 1, chapter 1, page 1)
    // plus restricted private book 2 and private page 2.
    $publicImagePath = '/uploads/images/gallery/2026-12/public-diagram.png';
    $publicThumbPath = '/uploads/images/gallery/2026-12/thumbs-150-150/public-diagram.png';
    $privateImagePath = '/uploads/images/gallery/2026-12/private-diagram.png';
    $privateThumbPath = '/uploads/images/gallery/2026-12/thumbs-150-150/private-diagram.png';
    $privateCoverPath = '/uploads/images/cover_book/2026-12/private-cover.png';
    $attachmentRelPath = 'uploads/files/2026-12/rehearsal-spec.txt';

    writeBinaryFile('/bookstack/storage' . $publicImagePath, makePngBytes(32, 110, 167));
    writeBinaryFile('/bookstack/storage' . $publicThumbPath, makePngBytes(32, 110, 167));
    writeBinaryFile('/bookstack/storage' . $privateImagePath, makePngBytes(180, 40, 40));
    writeBinaryFile('/bookstack/storage' . $privateThumbPath, makePngBytes(180, 40, 40));
    writeBinaryFile('/bookstack/storage' . $privateCoverPath, makePngBytes(90, 30, 130));
    writeBinaryFile('/bookstack/storage/' . $attachmentRelPath, "OxShelf rehearsal attachment payload\n");

    $publicPageHtml = '<h1 id="bkmrk-rehearsal">Rehearsal Page One</h1>'
        . '<p>Unique search beacon: RehearsalBeaconAlpha.</p>'
        . '<p>Link to overlapping chapter: <a href="' . $appUrl . '/books/shared-book/chapter/shared-chapter">Rehearsal Chapter 1</a></p>'
        . '<p><img src="' . $appUrl . $publicImagePath . '" alt="Public diagram"></p>';
    $publicPageText = "Rehearsal Page One Unique search beacon: RehearsalBeaconAlpha. Link to overlapping chapter: Rehearsal Chapter 1";

    $privatePageHtml = '<h1 id="bkmrk-vault">Secret Blueprint Two</h1>'
        . '<p>Restricted token: VaultSecretOmega.</p>'
        . '<p><img src="' . $appUrl . $privateImagePath . '" alt="Private diagram"></p>';
    $privatePageText = "Secret Blueprint Two Restricted token: VaultSecretOmega.";

    DB::table('entities')->insert([
        [
            'id' => 1, 'type' => 'bookshelf', 'name' => 'Rehearsal Shelf 1', 'slug' => 'shared-shelf',
            'book_id' => null, 'chapter_id' => null, 'priority' => 0,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
        [
            'id' => 1, 'type' => 'book', 'name' => 'Rehearsal Book 1', 'slug' => 'shared-book',
            'book_id' => null, 'chapter_id' => null, 'priority' => 0,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
        [
            'id' => 1, 'type' => 'chapter', 'name' => 'Rehearsal Chapter 1', 'slug' => 'shared-chapter',
            'book_id' => 1, 'chapter_id' => null, 'priority' => 1,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
        [
            'id' => 1, 'type' => 'page', 'name' => 'Rehearsal Page 1', 'slug' => 'shared-page',
            'book_id' => 1, 'chapter_id' => 1, 'priority' => 1,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
        [
            'id' => 2, 'type' => 'book', 'name' => 'Private Vault 2', 'slug' => 'private-vault',
            'book_id' => null, 'chapter_id' => null, 'priority' => 0,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
        [
            'id' => 2, 'type' => 'page', 'name' => 'Secret Blueprint 2', 'slug' => 'secret-blueprint',
            'book_id' => 2, 'chapter_id' => 0, 'priority' => 1,
            'created_at' => $now, 'updated_at' => $now, 'deleted_at' => null,
            'created_by' => $admin->id, 'updated_by' => $admin->id, 'owned_by' => $admin->id,
        ],
    ]);

    $publicImageId = DB::table('images')->insertGetId([
        'name' => 'public-diagram.png',
        'url' => $appUrl . $publicImagePath,
        'path' => $publicImagePath,
        'type' => 'gallery',
        'uploaded_to' => 1,
        'created_by' => $admin->id,
        'updated_by' => $admin->id,
        'created_at' => $now,
        'updated_at' => $now,
    ]);
    $privateImageId = DB::table('images')->insertGetId([
        'name' => 'private-diagram.png',
        'url' => $appUrl . $privateImagePath,
        'path' => $privateImagePath,
        'type' => 'gallery',
        'uploaded_to' => 2,
        'created_by' => $admin->id,
        'updated_by' => $admin->id,
        'created_at' => $now,
        'updated_at' => $now,
    ]);
    $privateCoverId = DB::table('images')->insertGetId([
        'name' => 'private-cover.png',
        'url' => $appUrl . $privateCoverPath,
        'path' => $privateCoverPath,
        'type' => 'cover_book',
        'uploaded_to' => 2,
        'created_by' => $admin->id,
        'updated_by' => $admin->id,
        'created_at' => $now,
        'updated_at' => $now,
    ]);

    DB::table('entity_container_data')->insert([
        [
            'entity_id' => 1, 'entity_type' => 'bookshelf',
            'description' => 'Shelf one description', 'description_html' => '<p>Shelf one description</p>',
            'default_template_id' => null, 'image_id' => null, 'sort_rule_id' => null,
        ],
        [
            'entity_id' => 1, 'entity_type' => 'book',
            'description' => 'Book one description', 'description_html' => '<p>Book one description</p>',
            'default_template_id' => null, 'image_id' => null, 'sort_rule_id' => null,
        ],
        [
            'entity_id' => 1, 'entity_type' => 'chapter',
            'description' => 'Chapter one description', 'description_html' => '<p>Chapter one description</p>',
            'default_template_id' => null, 'image_id' => null, 'sort_rule_id' => null,
        ],
        [
            'entity_id' => 2, 'entity_type' => 'book',
            'description' => 'Private book description', 'description_html' => '<p>Private book description</p>',
            'default_template_id' => null, 'image_id' => $privateCoverId, 'sort_rule_id' => null,
        ],
    ]);

    DB::table('entity_page_data')->insert([
        [
            'page_id' => 1, 'draft' => 0, 'template' => 0, 'revision_count' => 1,
            'editor' => 'wysiwyg', 'html' => $publicPageHtml, 'text' => $publicPageText, 'markdown' => '',
        ],
        [
            'page_id' => 2, 'draft' => 0, 'template' => 0, 'revision_count' => 1,
            'editor' => 'wysiwyg', 'html' => $privatePageHtml, 'text' => $privatePageText, 'markdown' => '',
        ],
    ]);

    DB::table('bookshelves_books')->insert([
        ['bookshelf_id' => 1, 'book_id' => 1, 'order' => 0],
    ]);

    // Restrict Private Vault 2 so only Admin can view/edit it (fallback deny for all others).
    DB::table('entity_permissions')->insert([
        [
            'entity_id' => 2, 'entity_type' => 'book', 'role_id' => 0,
            'view' => 0, 'create' => 0, 'update' => 0, 'delete' => 0,
        ],
        [
            'entity_id' => 2, 'entity_type' => 'book', 'role_id' => $adminRole->id,
            'view' => 1, 'create' => 1, 'update' => 1, 'delete' => 1,
        ],
    ]);

    // Seed comments, tags, page revision, and file attachment.
    DB::table('comments')->insert([
        'commentable_id' => 1,
        'commentable_type' => 'page',
        'html' => '<p>Rehearsal comment on page 1</p>',
        'parent_id' => null,
        'local_id' => 1,
        'created_by' => $member->id,
        'updated_by' => $member->id,
        'created_at' => $now,
        'updated_at' => $now,
        'content_ref' => '',
        'archived' => 0,
    ]);

    DB::table('tags')->insert([
        [
            'entity_id' => 1, 'entity_type' => 'book', 'name' => 'stage', 'value' => 'rehearsal',
            'order' => 0, 'created_at' => $now, 'updated_at' => $now,
        ],
        [
            'entity_id' => 1, 'entity_type' => 'page', 'name' => 'owner', 'value' => 'ops',
            'order' => 0, 'created_at' => $now, 'updated_at' => $now,
        ],
    ]);

    DB::table('page_revisions')->insert([
        'page_id' => 1,
        'name' => 'Rehearsal Page 1',
        'html' => $publicPageHtml,
        'text' => $publicPageText,
        'slug' => 'shared-page',
        'book_slug' => 'shared-book',
        'created_by' => $admin->id,
        'created_at' => $now,
        'updated_at' => $now,
        'type' => 'version',
        'markdown' => '',
        'summary' => 'Initial BookStack v26.09.3 revision',
        'revision_number' => 1,
    ]);

    $attachmentId = DB::table('attachments')->insertGetId([
        'name' => 'Rehearsal Spec',
        'path' => $attachmentRelPath,
        'extension' => 'txt',
        'uploaded_to' => 1,
        'external' => 0,
        'order' => 1,
        'created_by' => $admin->id,
        'updated_by' => $admin->id,
        'created_at' => $now,
        'updated_at' => $now,
    ]);

    // Materialize BookStack's own permission, reference, and search indexes before cutover.
    app(JointPermissionBuilder::class)->rebuildForAll();
    app(ReferenceStore::class)->updateForAll();
    app(SearchIndex::class)->indexAllEntities();

    echo json_encode([
        'tables' => $prefixedCount,
        'migrations' => $migrationCount,
        'admin_id' => $admin->id,
        'member_id' => $member->id,
        'viewer_id' => $viewer->id,
        'editor_role_id' => $editorRole->id,
        'totp_secret' => $totpSecret,
        'backup_code_to_spend' => $backupCodes[0],
        'active_api_token' => "$activeTokenId:$activeTokenSecret",
        'expired_api_token' => "$expiredTokenId:$expiredTokenSecret",
        'today_amsterdam' => $todayAmsterdam,
        'tomorrow_amsterdam' => $tomorrowAmsterdam,
        'public_image_id' => $publicImageId,
        'private_image_id' => $privateImageId,
        'private_cover_id' => $privateCoverId,
        'public_image_path' => $publicImagePath,
        'public_thumb_path' => $publicThumbPath,
        'private_image_path' => $privateImagePath,
        'private_thumb_path' => $privateThumbPath,
        'private_cover_path' => $privateCoverPath,
        'attachment_id' => $attachmentId,
    ], JSON_PRETTY_PRINT | JSON_THROW_ON_ERROR), "\n";
} catch (Throwable $e) {
    fwrite(STDERR, (string) $e . "\n");
    exit(1);
}
