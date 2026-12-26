# Native acceptance fixture

This standalone test workspace uses synthetic configuration and an isolated
GitHub-hosted VM per job. The workflow runs formatting, Clippy, locked tests
and release builds on Linux and Windows. The deployment jobs use pipes to
exercise the service under restricted accounts with four protected log files.

The scripts under `checks/` require disposable machines. They provision fresh
test data, check OS permissions against separate sentinel files, and simulate
a temporary loss of audit access. Never use them on a workstation with real
data. The interactive Windows checks use a generated pattern and inspect PNG
pixels in memory. The workflow does not upload screenshots or logs as artifacts.
