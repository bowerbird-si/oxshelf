<?php
// Execute the unmodified BookStack v26.09.3 scenario methods (MIT, see NOTICE).
declare(strict_types=1);

use BookStack\Entities\Models\Page;
use BookStack\Entities\Repos\BookRepo;
use BookStack\Entities\Repos\ChapterRepo;
use BookStack\Entities\Repos\PageRepo;
use BookStack\Permissions\PermissionsRepo;
use BookStack\Users\Models\Role;
use BookStack\Users\Models\User;
use Illuminate\Contracts\Console\Kernel;
use Illuminate\Support\Facades\DB;
use Tests\Helpers\EntityProvider;
use Tests\Helpers\PermissionsProvider;
use Tests\Helpers\UserRoleProvider;

$bookstackDir = getenv('BOOKSTACK_DIR') ?: '/bookstack';
$withProvenance = in_array('--with-provenance', array_slice($argv, 1), true);
chdir($bookstackDir);
require 'vendor/autoload.php';
require 'tests/Helpers/EntityProvider.php';
require 'tests/Helpers/UserRoleProvider.php';
require 'tests/Helpers/PermissionsProvider.php';

// Use deterministic records instead of the upstream helpers' Faker factories.
final class ScenarioUsers extends UserRoleProvider
{
    private int $roleCount = 0;

    public function newUser(array $attrs = []): User
    {
        $user = (new User())->forceFill($attrs + [
            'name' => 'Scenario user',
            'email' => 'reader@example.test',
            'slug' => 'scenario-user',
            'password' => '!',
            'email_confirmed' => true,
        ]);
        $user->save();
        return $user;
    }

    public function createRole(array $rolePermissions = []): Role
    {
        $label = ['Role A', 'Role B'][$this->roleCount++];
        return app(PermissionsRepo::class)->saveNewRole([
            'display_name' => $label,
            'description' => '',
            'permissions' => $rolePermissions,
        ]);
    }

    public function editor(): User
    {
        if ($this->editor === null) {
            $this->editor = $this->newUser([
                'name' => 'Scenario editor',
                'email' => 'editor@example.test',
                'slug' => 'scenario-editor',
            ]);
            $this->editor->attachRole(Role::getRole('Editor'));
        }

        return $this->editor;
    }
}

// Replace only the PHPUnit base class. The test methods and their permission
// mutations still come from BookStack's pinned source.
class ScenarioProbe
{
    protected EntityProvider $entities;
    protected UserRoleProvider $users;
    protected PermissionsProvider $permissions;
    private ?array $report = null;

    public function __construct()
    {
        $this->entities = new EntityProvider();
        $this->users = new ScenarioUsers();
        $this->permissions = new PermissionsProvider($this->users);
    }

    public function run(string $method): array
    {
        DB::beginTransaction();
        try {
            auth()->setUser($this->users->admin());
            $book = app(BookRepo::class)->create(['name' => 'Scenario book']);
            $chapter = app(ChapterRepo::class)->create(['name' => 'Scenario chapter'], $book);
            $pages = app(PageRepo::class);
            $pages->publishDraft($pages->getNewDraftPage($chapter), [
                'name' => 'Scenario page',
                'html' => '',
            ]);

            $this->$method();
            return $this->report ?? throw new RuntimeException("No visibility assertion in $method");
        } finally {
            auth()->forgetUser();
            DB::rollBack();
        }
    }

    protected function assertVisibleToUser(Page $page, User $user): void
    {
        $this->capture($page, $user, true);
    }

    protected function assertNotVisibleToUser(Page $page, User $user): void
    {
        $this->capture($page, $user, false);
    }

    private function capture(Page $page, User $user, bool $expected): void
    {
        if ($this->report !== null) {
            throw new RuntimeException('Multiple visibility assertions in a single scenario');
        }

        auth()->setUser($user);
        $joint = DB::table('joint_permissions as j')
            ->leftJoin('roles as r', 'r.id', '=', 'j.role_id')
            ->where('j.entity_type', 'page')
            ->where('j.entity_id', $page->id)
            ->get(['r.display_name', 'j.status', 'j.owner_id'])
            ->map(static function (object $row) use ($page): array {
                if ($row->display_name === null || ($row->owner_id !== null && (int) $row->owner_id !== (int) $page->owned_by)) {
                    throw new RuntimeException('Invalid role or owner in materialized permission row: ' . json_encode($row, JSON_THROW_ON_ERROR));
                }
                return [$row->display_name, (int) $row->status, $row->owner_id !== null];
            })
            ->all();
        usort($joint, static fn (array $a, array $b): int => strcmp($a[0], $b[0]));

        $this->report = [
            'func_view' => userCan('page-view', $page),
            'query_view' => Page::visible()->find($page->id) !== null,
            'expected_visible' => $expected,
            'joint_statuses' => $joint,
        ];
    }
}

class_alias(ScenarioProbe::class, 'Tests\Permissions\Scenarios\PermissionScenarioTestCase');

try {
    $app = require 'bootstrap/app.php';
    $app->make(Kernel::class)->bootstrap();
    if (DB::connection()->getDatabaseName() !== 'bookstack' || DB::connection()->getTablePrefix() !== '') {
        throw new RuntimeException('Use the unprefixed BookStack fixture database');
    }

    $report = [];
    foreach ([
        'entity_role' => ['EntityRolePermissionsTest', 29],
        'role_content' => ['RoleContentPermissionsTest', 6],
    ] as $group => [$shortName, $expectedCount]) {
        require "tests/Permissions/Scenarios/$shortName.php";
        $class = new ReflectionClass('Tests\\Permissions\\Scenarios\\' . $shortName);
        $methods = array_filter(
            $class->getMethods(ReflectionMethod::IS_PUBLIC),
            static fn (ReflectionMethod $method): bool => str_starts_with($method->name, 'test_'),
        );
        if (count($methods) !== $expectedCount) {
            throw new RuntimeException("Unexpected scenario count for $group");
        }
        foreach ($methods as $method) {
            $name = "$group::{$method->name}";
            try {
                $report[$name] = $class->newInstance()->run($method->name);
            } catch (Throwable $e) {
                throw new RuntimeException("$name failed", 0, $e);
            }
        }
    }
    ksort($report, SORT_STRING);
    if ($withProvenance) {
        $upstreamRepo = getenv('KIT_UPSTREAM_REPOSITORY') ?: 'github.com/BookStackApp/BookStack';
        $upstreamVersion = getenv('KIT_UPSTREAM_VERSION') ?: 'v26.09.3';
        $upstreamCommit = getenv('KIT_UPSTREAM_COMMIT') ?: 'bf680915b6dbaf93eee5234ec72dc33bc5abafbf';
        $packageVersion = ltrim($upstreamVersion, 'v');
        $payload = [
            'generated_by' => [
                'generator' => 'conformance/bookstack/regenerate-baseline.sh',
                'php' => PHP_VERSION,
                'packages' => [
                    'bookstackapp/bookstack' => $packageVersion,
                ],
                'upstream' => [
                    'repository' => $upstreamRepo,
                    'version' => $upstreamVersion,
                    'commit' => $upstreamCommit,
                ],
            ],
            'scenarios' => $report,
        ];
        echo json_encode($payload, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
    } else {
        echo json_encode($report, JSON_PRETTY_PRINT | JSON_THROW_ON_ERROR), "\n";
    }
} catch (Throwable $e) {
    fwrite(STDERR, (string) $e . "\n");
    exit(1);
}
