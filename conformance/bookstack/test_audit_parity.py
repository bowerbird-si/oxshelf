#!/usr/bin/env python3
"""Unit tests for conformance/bookstack/audit-parity.py."""

import importlib.util
import sys
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("audit-parity.py")
SPEC = importlib.util.spec_from_file_location("audit_parity", MODULE_PATH)
assert SPEC and SPEC.loader
audit_parity = importlib.util.module_from_spec(SPEC)
sys.modules["audit_parity"] = audit_parity
SPEC.loader.exec_module(audit_parity)


class AuditParityTests(unittest.TestCase):
    def test_snapshot_detects_empty_css_vars_and_blank_timestamps(self) -> None:
        html = """
        <html><head><title>OxShelf</title>
        <link rel="stylesheet" href="/dist/styles.css">
        <style>:root { --color-primary: #206ea7; --color-book: ; }</style>
        </head><body>
        <div class="entity-meta"><span>Created </span></div>
        </body></html>
        """
        snap = audit_parity.parse_page_snapshot("https://example.test", 200, {}, html)
        self.assertEqual(snap["css_empty"], ["--color-book"])
        self.assertTrue(snap["blank_timestamps"])
        self.assertTrue(snap["has_styles"])

    def test_snapshot_does_not_flag_sort_label_created_as_blank_timestamp(self) -> None:
        html = """
        <html><head><title>Users | OxShelf</title>
        <link rel="stylesheet" href="/dist/styles.css">
        <style>:root { --color-primary: #206ea7; --color-book: #077b70; }</style>
        </head><body>
        <a data-sort-value="created_at">Created</a>
        <div class="entity-meta"><span>Created 2 minutes ago by Admin</span></div>
        </body></html>
        """
        snap = audit_parity.parse_page_snapshot("https://example.test", 200, {}, html)
        self.assertEqual(snap["css_empty"], [])
        self.assertFalse(snap["blank_timestamps"])

    def test_snapshot_captures_double_h1_titles(self) -> None:
        html = """
        <html><head><title>Overview | OxShelf</title>
        <link rel="stylesheet" href="/dist/styles.css">
        </head><body>
        <h1 id="bkmrk-page-title">Overview</h1>
        <h1>Overview</h1>
        </body></html>
        """
        snap = audit_parity.parse_page_snapshot("https://example.test", 200, {}, html)
        self.assertEqual(snap["h1"], ["Overview", "Overview"])
        self.assertTrue(audit_parity.ENTITY_VIEW_RE.match("/books/handbook/page/overview"))

    def test_intentional_create_page_safe_get_divergence(self) -> None:
        self.assertIsNotNone(
            audit_parity.match_intentional_divergence("/books/guide/create-page", 302, 200)
        )
        self.assertIsNotNone(
            audit_parity.match_intentional_divergence("/books/guide/chapter/intro/create-page", 302, 200)
        )
        self.assertIsNone(
            audit_parity.match_intentional_divergence("/books/guide/edit", 302, 200)
        )
        self.assertIsNone(
            audit_parity.match_intentional_divergence("/books/guide/create-page", 200, 500)
        )

    def test_redirect_location_normalization(self) -> None:
        bs = audit_parity.parse_page_snapshot(
            "http://127.0.0.1:8080", 302, {"Location": "http://127.0.0.1:8080/settings/features"}, ""
        )
        ox = audit_parity.parse_page_snapshot(
            "http://127.0.0.1:8081", 302, {"Location": "http://127.0.0.1:8081/settings/customization"}, ""
        )
        self.assertEqual(bs["location"], "/settings/features")
        self.assertNotEqual(bs["location"], ox["location"])
        # Anchored prefix strip must not collapse external redirect URLs that embed the base URL
        ext_bs = audit_parity.parse_page_snapshot(
            "http://127.0.0.1:8080",
            302,
            {"Location": "https://other.example/?next=http://127.0.0.1:8080/x"},
            "",
        )
        ext_ox = audit_parity.parse_page_snapshot(
            "http://127.0.0.1:8081",
            302,
            {"Location": "https://other.example/?next=http://127.0.0.1:8081/x"},
            "",
        )
        self.assertNotEqual(ext_bs["location"], ext_ox["location"])
        self.assertEqual(ext_bs["location"], "https://other.example/?next=http://127.0.0.1:8080/x")

    def test_routes_baseline_present_and_complete(self) -> None:
        routes_file = Path(__file__).with_name("routes.expected.json")
        self.assertTrue(routes_file.is_file())
        data = audit_parity.json.loads(routes_file.read_text(encoding="utf-8"))
        self.assertEqual(data["upstream_version"], "v26.09.3")
        self.assertEqual(data["total"], 343)
        self.assertEqual(data["web_count"], 260)
        self.assertEqual(data["api_count"], 83)


if __name__ == "__main__":
    unittest.main()
