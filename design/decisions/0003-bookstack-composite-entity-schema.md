# 0003. Keep the BookStack composite entity schema

- Date: 2026-12-06
- Status: accepted

## Context

BookStack v26.09.3 stores entities of multiple types in one table. A page and a book can have the same ID. The Laravel for Rust 0.2 model derive expects a single key.

## Decision

Keep BookStack's column, key and collation definitions. Derive a SQL snapshot from the migrations at the pinned upstream commit. Use SQLx with explicit type and ID predicates rather than making IDs globally unique or adding an ORM-only key.

## Consequences

An already migrated BookStack database can boot without data changes. For fresh installs, the application writes the same ledger and seed structure, with no usable default password. Older or partially initialized schemas require operator intervention. No generic upgrade or portability to other engines is implied.
