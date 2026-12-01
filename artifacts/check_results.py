import json
import os

results_path = os.path.join(os.path.dirname(__file__), 'artifacts', 'test_results.json')
acceptance_path = os.path.join(os.path.dirname(__file__), 'artifacts', 'test_baseline_acceptance.json')

try:
    with open(results_path, 'r') as f:
        results = json.load(f)
    print('Test Results:', results)
except FileNotFoundError:
    print(f'File not found: {results_path}')

try:
    with open(acceptance_path, 'r') as f:
        acceptance = json.load(f)
    print('Acceptance Signal:', acceptance)
except FileNotFoundError:
    print(f'File not found: {acceptance_path}')
