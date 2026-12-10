## Acceptance Signal

- **Status**: CLOSED
- **Evidence**: `python -m pytest tests/test_ames_health_probe.py -v` passed with exit code 0.
- **Acceptance Criteria Met**:
  - AMES service health probe is functional.
  - Control-plane visibility restored.
  - Rollout strategy (canary) metadata preserved.

## Rollback Steps

1. Revert changes to `requirements.md` to remove acceptance signal and rollback steps.
2. If Ansible playbook was executed, run `ansible-playbook -i inventory/hosts.ini --tags rollback ames_web_site.yml` (if applicable).
3. Verify service health probe returns expected failure state if rollback is successful.