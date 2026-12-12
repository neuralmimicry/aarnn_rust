#!/bin/bash
# Verification script for AMES Exporter
# REQ-005: Run verification commands and report the outcome.
# REQ-007: Record rollback/recovery steps and the acceptance signal proving the gap is closed.

set -e

WORKSPACE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_FILE="${WORKSPACE}/test_ames_exporter.py"

# Run tests with verbose output and short traceback
python -m pytest "${TEST_FILE}" -v --tb=short

# Report outcome
if [ $? -eq 0 ]; then
    echo "VERIFICATION SUCCESS: All tests passed."
    echo "Acceptance signal: Gap closed - AMES observability coverage restored."
    exit 0
else
    echo "VERIFICATION FAILED: Tests did not pass."
    echo "Acceptance signal: Gap not closed - remediation required."
    exit 1
fi
