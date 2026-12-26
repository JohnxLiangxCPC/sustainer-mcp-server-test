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

# OS-level negative cases are confined to a fresh scratch subtree. The service
# itself never receives these paths and no real stream is a test target.
sudo install -d -m 0755 "$root/check" "$root/check/empty"
sudo install -o root -g "$group" -m 0620 /dev/null "$root/check/fixture"
printf 'marker' | sudo tee "$root/check/fixture" >/dev/null
sudo chattr +a "$root/check/fixture"
setpriv --no-new-privs python3 - "$root" <<'PY'
import os, pathlib, re, sys
root = pathlib.Path(sys.argv[1])
assert re.fullmatch(r"/var/lib/mcp-native\.[a-zA-Z0-9]{8}",str(root))
assert root.stat().st_uid == 0 and os.geteuid() != 0
p = root / "check"
empty, target = p / "empty", p / "fixture"
ids = [f.stat().st_ino for f in [p, empty, target]]
for attempt in (lambda: os.rmdir(empty), lambda: os.rename(p, root / "moved"),
                lambda: os.rename(empty, p / "other"), lambda: os.unlink(target),
                lambda: os.truncate(target,0), lambda: os.replace(target,p / "replacement")):
    try:
        attempt()
    except PermissionError:
        continue
    raise AssertionError("OS permitted an unexpected change")
assert ids == [f.stat().st_ino for f in [p,empty,target]]
with target.open("ab") as f:
    f.write(b" appended")
    f.flush()
    os.fsync(f.fileno())
PY
test "$(sudo cat "$root/check/fixture")" = 'marker appended'
echo 'Protected fixture denied six OS mutations and retained its original content.'

for level in trace error; do
    sed -e "s/level = \"info\"/level = \"$level\"/" -e 's/backend = "none"/backend = "auto"/' \
        -e 's/"filesystem.file.read"/"filesystem.file.read", "desktop.screen.capture"/' \
        -e 's/queue_capacity = 16/queue_capacity = 1/' \
        -e 's/queue_timeout_secs = 120/queue_timeout_secs = 1/' "$root/config.toml" |
        sudo tee "$root/$level.toml" >/dev/null
done
sed 's/enabled = true/enabled = false/' "$root/config.toml" | sudo tee "$root/disabled.toml" >/dev/null
sudo ln -s "$root/logs" "$root/alias"
sudo install -d -m 0775 "$root/unprotected"
sed 's/max_file_size_mb = 100/max_file_size_mb = 1/' "$root/config.toml" | sudo tee "$root/rotation.toml" >/dev/null
sed 's@/input@/logs@' "$root/config.toml" | sudo tee "$root/overlap.toml" >/dev/null
for variant in alias unprotected; do
    sed "s@/logs@/$variant@" "$root/config.toml" | sudo tee "$root/$variant.toml" >/dev/null
done
python3 checks/linux-client.py "$root" "$root"

sudo install -d -m 0755 "$root/shadow"
sudo install -o root -g "$group" -m 0620 /dev/null "$root/shadow/audit.log"
sudo chattr +a "$root/shadow/audit.log"
export SUSTAINER_TEST_LOG_ROOT="$root/logs"
cargo test --locked -p mcp-logging deployed_identity_date_and_storage_faults -- --ignored
test ! -s "$root/shadow/audit.log"
test "$before" = "$(stat -Lc '%d:%i' "$root/logs")"
echo 'Protected identity, date and storage simulations verified.'
