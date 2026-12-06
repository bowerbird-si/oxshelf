"""Compare the pinned BookStack scenario report with the OxShelf report."""

import collections
import json
import sys


COUNTS = {"entity_role": 29, "role_content": 6}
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
    counts = collections.Counter()
    for name, result in report.items():
        group, _, method = name.partition("::")
        if group not in COUNTS or not method.startswith("test_"):
            raise ValueError(f"{path}: invalid scenario name {name!r}")
        counts[group] += 1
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
    if counts != COUNTS:
        raise ValueError(f"{path}: expected {COUNTS}, got {dict(counts)}")
    return report


def compare(php, rust):
    if php.keys() != rust.keys():
        raise ValueError(
            f"Missing from Rust: {sorted(php.keys() - rust.keys())}; "
            f"missing from PHP: {sorted(rust.keys() - php.keys())}"
        )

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

    total = sum(COUNTS.values())
    print("PHP / Rust exact matches: " + ", ".join(
        f"{field} {matches[field]}/{total}" for field in (*VIEWS, "joint_statuses")
    ), flush=True)
    if errors:
        raise ValueError("\n".join(errors))
    print("35/35 scenarios passed (29 entity role, 6 role content).")


if __name__ == "__main__":
    try:
        compare(read_report(sys.argv[1]), read_report(sys.argv[2]))
    except ValueError as error:
        sys.exit(str(error))
