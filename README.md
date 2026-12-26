# Native acceptance fixture

This self-contained Rust workspace runs the Linux and Windows build and test
matrix. The sample configurations are synthetic parser fixtures. They cannot
enable an unprotected service. The Linux job also provisions an ephemeral append-only fixture when supported.
Deployment and interactive desktop cases require an isolated host.
