import subprocess
import sys

if __name__ == '__main__':
    if len(sys.argv) < 4:
        print('Usage: run_check_safe.py <script_path> <target> <dry_run_flag>')
        sys.exit(1)
    
    script_path = sys.argv[1]
    target = sys.argv[2]
    dry_run = sys.argv[3] == '--dry-run'
    
    # Construct the command to run
    cmd = ['bash', script_path, '--target', target, '--dry-run' if dry_run else '']
    
    try:
        result = subprocess.run(cmd, check=False, capture_output=True, text=True)
        print(result.stdout)
        if result.stderr:
            print(result.stderr, file=sys.stderr)
        sys.exit(result.returncode)
    except Exception as e:
        print(f'Error executing command: {e}', file=sys.stderr)
        sys.exit(1)
