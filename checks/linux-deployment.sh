#!/usr/bin/env bash
# Fresh, ephemeral hosted runner only. Provision outside checkout and temp scopes.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
root=$(sudo mktemp -d /var/lib/mcp-native.XXXXXXXX)
group=$(id -gn)
sudo chmod 0755 "$root"
sudo install -d -m 0755 "$root/input" "$root/logs"
printf 'R1,10k' | sudo tee "$root/input/bom.txt" >/dev/null
printf 'R1,10k!' | sudo tee "$root/input/oversized.txt" >/dev/null
sudo ln -s "$root/config.toml" "$root/input/outside-link"
sed "s@/opt/fixture@$root@g;s/max_read_bytes = 1048576/max_read_bytes = 6/" config.toml | sudo tee "$root/config.toml" >/dev/null
sudo chmod 0644 "$root/config.toml"
for stream in system tool audit error; do
    sudo install -o root -g "$group" -m 0620 /dev/null "$root/logs/$stream.log"
    if ! sudo chattr +a "$root/logs/$stream.log"; then
        echo "::warning::Runner lacks append-only filesystem support. Deployment case was not run."
        exit 0
    fi
done
before=$(stat -Lc '%d:%i' "$root/logs")
export SUSTAINER_TEST_CONFIG="$root/config.toml"
cargo test --locked -p sustainer-mcp-server --test workstation deployed_file_read_and_recovery -- --ignored
test "$before" = "$(stat -Lc '%d:%i' "$root/logs")"
for stream in system tool audit error; do
    sudo cat "$root/logs/$stream.log" | python3 -c '
import json, sys
lines = sys.stdin.readlines()
assert lines
for line in lines:
    event = json.loads(line)
    assert all(k in event for k in ("request_id", "event", "status", "device_id", "duration_ms"))
    assert not any(v in line for v in ("R1,10k", "bom.txt", "/var/lib/", "outside-link"))
'
done
echo 'Protected deployment and all four streams verified.'
