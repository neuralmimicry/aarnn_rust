#!/bin/bash
# Wrapper to run Python verification scripts in strict mode
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"

# Ensure we are in the project root or solver workspace
if [ -d "$PROJECT_ROOT" ]; then
  cd "$PROJECT_ROOT"
fi

# Execute the Python script using the full path to avoid ambiguity
if [ -f "$SCRIPT_DIR/../scripts/verify_smoke_tests_wrapper_safe.py" ]; then
  python3 "$SCRIPT_DIR/../scripts/verify_smoke_tests_wrapper_safe.py"
else
  echo "Error: Python script not found at expected location."
  exit 1
fi
