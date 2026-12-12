import os
import sys

if len(sys.argv) < 2:
    print("Usage: set_permissions.py <file_path>", file=sys.stderr)
    sys.exit(1)

file_path = sys.argv[1]
try:
    os.chmod(file_path, os.stat(file_path).st_mode | 0o111)
    print(f"Made executable: {file_path}")
except Exception as e:
    print(f"Error setting permissions on {file_path}: {e}", file=sys.stderr)
    sys.exit(1)
