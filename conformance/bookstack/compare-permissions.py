"""Compare the pinned BookStack scenario report with the OxShelf report."""

import collections
import json
import sys


# BookStack v26.09.3, tests/Permissions/Scenarios. Do not derive from either report.
CANONICAL_NAMES = frozenset({
    "entity_role::test_01_explicit_allow",
    "entity_role::test_02_explicit_deny",
    "entity_role::test_03_same_level_conflicting",
    "entity_role::test_20_inherit_allow",
    "entity_role::test_21_inherit_deny",
    "entity_role::test_22_same_level_conflict_inherit",
    "entity_role::test_30_child_inherit_override_allow",
    "entity_role::test_31_child_inherit_override_deny",
    "entity_role::test_40_multi_role_inherit_conflict_override_deny",
    "entity_role::test_41_multi_role_inherit_conflict_retain_allow",
    "entity_role::test_50_role_override_allow",
    "entity_role::test_51_role_override_deny",
    "entity_role::test_60_inherited_role_override_allow",
    "entity_role::test_61_inherited_role_override_deny",
    "entity_role::test_62_inherited_role_override_deny_on_own",
    "entity_role::test_70_multi_role_inheriting_deny",
    "entity_role::test_71_multi_role_inheriting_deny_on_own",
    "entity_role::test_75_multi_role_inherited_deny_via_parent",
    "entity_role::test_76_multi_role_inherited_deny_via_parent_on_own",
    "entity_role::test_80_fallback_override_allow",
    "entity_role::test_81_fallback_override_deny",
    "entity_role::test_84_fallback_override_allow_multi_role",
    "entity_role::test_85_fallback_override_deny_multi_role",
    "entity_role::test_86_fallback_override_allow_inherit",
    "entity_role::test_87_fallback_override_deny_inherit",
    "entity_role::test_88_fallback_override_allow_multi_role_inherit",
    "entity_role::test_89_fallback_override_deny_multi_role_inherit",
    "entity_role::test_90_fallback_overrides_parent_entity_role_deny",
    "entity_role::test_91_fallback_overrides_parent_entity_role_inherit",
    "role_content::test_01_allow",
    "role_content::test_02_deny",
    "role_content::test_10_allow_on_own_with_own",
    "role_content::test_11_deny_on_other_with_own",
    "role_content::test_20_multiple_role_conflicting_all",
    "role_content::test_21_multiple_role_conflicting_own",
})
VIEWS = ("func_view", "query_view", "expected_visible")
DEFAULT_ROLES = {"Admin", "Editor", "Public", "Viewer", "Role A"}


def unique_object(entries):
    obj = {}
    for key, value in entries:
        if key in obj:
            raise ValueError(f"duplicate JSON key {key!r}")
        obj[key] = value
    return obj


def read_report(path):
    with open(path, encoding="utf-8") as file:
        report = json.load(file, object_pairs_hook=unique_object)
    if type(report) is not dict:
        raise ValueError(f"{path}: expected an object keyed by scenario")
    if report.keys() != CANONICAL_NAMES:
        raise ValueError(
            f"{path}: missing scenarios: {sorted(CANONICAL_NAMES - report.keys())}; "
            f"unexpected scenarios: {sorted(report.keys() - CANONICAL_NAMES)}"
        )
    for name, result in report.items():
        if type(result) is not dict or set(result) != {*VIEWS, "joint_statuses"}:
            raise ValueError(f"{path}: invalid fields for {name}: {result!r}")
        if any(type(result[field]) is not bool for field in VIEWS):
            raise ValueError(f"{path}: non-boolean visibility for {name}: {result!r}")
        rows = result["joint_statuses"]
        roles = []
        if type(rows) is not list:
            raise ValueError(f"{path}: missing joint status rows for {name}")
        for row in rows:
            if (
                type(row) is not list or len(row) != 3 or type(row[0]) is not str
                or type(row[1]) is not int or row[1] not in range(4)
                or type(row[2]) is not bool
            ):
                raise ValueError(f"{path}: invalid joint status row for {name}: {row!r}")
            roles.append(row[0])
        if roles != sorted(set(roles)) or set(roles) not in (DEFAULT_ROLES, DEFAULT_ROLES | {"Role B"}):
            raise ValueError(f"{path}: missing, duplicate, or unsorted roles for {name}: {roles!r}")
    return report


def compare(php, rust):
    errors = []
    matches = collections.Counter()
    for name in sorted(php):
        before, after = php[name], rust[name]
        for engine, row in (("PHP", before), ("Rust", after)):
            if not row["func_view"] == row["query_view"] == row["expected_visible"]:
                errors.append(f"{name} {engine} expected visibility: { {field: row[field] for field in VIEWS} }")
        for field in (*VIEWS, "joint_statuses"):
            if before[field] == after[field]:
                matches[field] += 1
            else:
                errors.append(f"{name} {field}: PHP={before[field]!r}; Rust={after[field]!r}")

    total = len(CANONICAL_NAMES)
    print("PHP / Rust exact matches: " + ", ".join(
        f"{field} {matches[field]}/{total}" for field in (*VIEWS, "joint_statuses")
    ), flush=True)
    if errors:
        raise ValueError("\n".join(errors))
    joint_rows = sum(len(result["joint_statuses"]) for result in php.values())
    print(f"{total}/{total} scenarios passed with {joint_rows} matching joint_permissions rows.")


if __name__ == "__main__":
    try:
        compare(read_report(sys.argv[1]), read_report(sys.argv[2]))
    except ValueError as error:
        sys.exit(str(error))
