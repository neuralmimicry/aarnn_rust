#!/usr/bin/env python3
import subprocess
import sys
import os

# Resolve the path to the shell script relative to the current working directory
script_path = os.path.join(os.getcwd(), 'scripts', 'verify_smoke_tests_wrapper.sh')

# Check if the script exists
if not os.path.exists(script_path):
    print(f"Error: Script not found at {script_path}", file=sys.stderr)
    sys.exit(1)

# Execute the shell script using subprocess
try:
    result = subprocess.run(['bash', script_path], capture_output=True, text=True, check=False)
    print(result.stdout)
    if result.stderr:
        print(result.stderr, file=sys.stderr)
    sys.exit(result.returncode)
except Exception as e:
    print(f"Error executing script: {e}", file=sys.stderr)
    sys.exit(1)
