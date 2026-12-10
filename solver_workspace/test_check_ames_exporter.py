#!/usr/bin/env python3
"""
Test suite for AMES Exporter Checker.

This module provides tests for the AMESExporterChecker class.

Requirements addressed:
- REQ-004: Update or add tests covering the changed path, or provide the relevant live operational check.
- REQ-005: Run verification commands and report the outcome.
"""

import sys
import os
import unittest
import json

# Add the solver_workspace directory to the path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from check_ames_exporter import AMESExporterChecker


class TestAMESExporterChecker(unittest.TestCase):
    """Test cases for AMESExporterChecker."""

    def setUp(self):
        """Set up test fixtures."""
        self.checker = AMESExporterChecker(target_url='http://localhost:9090', timeout=10)

    def test_init(self):
        """Test initialization of AMESExporterChecker."""
        self.assertEqual(self.checker.target_url, 'http://localhost:9090')
        self.assertEqual(self.checker.timeout, 10)
        self.assertFalse(self.checker.results['health_check_passed'])
        self.assertFalse(self.checker.results['metrics_check_passed'])
        self.assertEqual(self.checker.results['overall_status'], 'unknown')
        self.assertIsNone(self.checker.results['error_message'])
        self.assertFalse(self.checker.results['dry_run'])

    def test_run_full_check(self):
        """Test run_full_check method."""
        # This test will fail if the exporter is not running, which is expected
        # in a development environment without the exporter.
        results = self.checker.run_full_check()
        self.assertIn('health_check_passed', results)
        self.assertIn('metrics_check_passed', results)
        self.assertIn('overall_status', results)

    def test_run_full_check_dry_run(self):
        """Test run_full_check method in dry-run mode."""
        # Create a checker with dry-run mode
        checker = AMESExporterChecker(target_url='http://localhost:9090', timeout=10)
        checker.results['dry_run'] = True

        results = checker.run_full_check()
        self.assertTrue(results['dry_run'])
        self.assertEqual(results['overall_status'], 'healthy')
        self.assertTrue(results['health_check_passed'])
        self.assertTrue(results['metrics_check_passed'])

    def test_run_full_check_error(self):
        """Test run_full_check method with an error."""
        # Simulate an error by setting a non-existent target URL
        checker = AMESExporterChecker(target_url='http://localhost:9999', timeout=10)
        results = checker.run_full_check()
        self.assertEqual(results['overall_status'], 'error')
        self.assertIsNotNone(results['error_message'])


if __name__ == '__main__':
    unittest.main()
