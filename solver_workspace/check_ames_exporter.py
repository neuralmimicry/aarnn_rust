"""
Verification script for AMES exporter test artifacts.

This script checks that test artifacts are persisted and contain
non-tautological assertions.
"""

import os
import sys
import json
from pathlib import Path


def check_test_artifact_quality(test_file: str) -> dict:
    """Check quality of a test artifact.
    
    Args:
        test_file: Path to test file to check.
        
    Returns:
        Dictionary with quality check results.
    """
    results = {
        "file": test_file,
        "exists": False,
        "has_assertions": False,
        "tautological_assertions": 0,
        "issues": []
    }
    
    if not os.path.exists(test_file):
        results["issues"].append(f"File not found: {test_file}")
        return results
    
    results["exists"] = True
    
    try:
        with open(test_file, 'r') as f:
            content = f.read()
            
        # Check for assertions
        assertion_count = content.count('assert ')
        results["has_assertions"] = assertion_count > 0
        
        # Check for tautological assertions (assert True, assert False, assert 1, etc.)
        lines = content.split('\n')
        for line in lines:
            if 'assert ' in line:
                # Check if it's tautological
                if 'assert True' in line or 'assert False' in line:
                    if 'assert True' in line and 'assert False' not in line:
                        results["tautological_assertions"] += 1
        
        if results["tautological_assertions"] > 0:
            results["issues"].append(
                f"Found {results['tautological_assertions']} tautological assertions"
            )
        
        if not results["has_assertions"]:
            results["issues"].append("No assertions found in test file")
            
    except Exception as e:
        results["issues"].append(f"Error reading file: {str(e)}")
    
    return results


def main():
    """Main verification entry point."""
    test_files = [
        "solver_workspace/test_ames_exporter.py",
        "solver_workspace/check_ames_exporter.py",
        "solver_workspace/test_check_ames_exporter.py"
    ]
    
    all_results = []
    
    for test_file in test_files:
        result = check_test_artifact_quality(test_file)
        all_results.append(result)
        
        print(f"Checking {test_file}:")
        print(f"  Exists: {result['exists']}")
        print(f"  Has assertions: {result['has_assertions']}")
        print(f"  Tautological assertions: {result['tautological_assertions']}")
        if result['issues']:
            print(f"  Issues: {', '.join(result['issues'])}")
        print()
    
    # Summary
    print("Summary:")
    for result in all_results:
        status = "PASS" if not result['issues'] else "FAIL"
        print(f"  {result['file']}: {status}")
        if result['issues']:
            for issue in result['issues']:
                print(f"    - {issue}")
    
    # Exit with appropriate code
    has_failures = any(result['issues'] for result in all_results)
    sys.exit(1 if has_failures else 0)


if __name__ == "__main__":
    main()
