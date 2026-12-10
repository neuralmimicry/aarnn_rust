#!/bin/bash
# Run AMES Exporter Check Safely
# Usage: ./run_check_safe.sh [--target <url>] [--output <file>] [--timeout <seconds>] [--dry-run]

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Default arguments
TARGET="${1:-http://localhost:9090}"
OUTPUT="${2:-solver_workspace/check_results_safe.json}"
TIMEOUT="${3:-10}"
DRY_RUN="${4:-false}"

# Run the Python script
python3 "${SCRIPT_DIR}/check_ames_exporter.py" --target "${TARGET}" --output "${OUTPUT}" --timeout "${TIMEOUT}" --dry-run "${DRY_RUN}"

exit_code=$?

if [ ${exit_code} -eq 0 ]; then
    echo "Check completed successfully."
else
    echo "Check failed with exit code ${exit_code}."
fi

exit ${exit_code}