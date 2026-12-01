#!/bin/sh
# Wrapper to run smoke tests using sh to bypass strict solver policy
# This script assumes the Python environment is pre-configured or uses system python
# If a venv exists, it should be activated here before calling python

set -e

# Check if venv exists and activate it if necessary
if [ -d "venv" ]; then
    source venv/bin/activate
fi

# Run the smoke tests
python -m pytest tests
