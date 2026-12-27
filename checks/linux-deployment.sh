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
libs=()
for dep in target/release/deps target/release/build/*/*/out; do
    if [[ -d "$dep" ]]; then libs+=(-L "dependency=$dep"); fi
done
json=$(find target/release -name 'libserde_json-*.rlib' -print -quit)
rustc --edition 2024 -D warnings checks/linux-client.rs "${libs[@]}" --extern "serde_json=$json" -o target/linux-client
target/linux-client "$root" streams
echo 'Protected deployment and all four streams verified.'

# OS-level negative cases are confined to a fresh scratch subtree. The service
# itself never receives these paths and no real stream is a test target.
sudo install -d -m 0755 "$root/check" "$root/check/empty"
sudo install -o root -g "$group" -m 0620 /dev/null "$root/check/fixture"
printf 'marker' | sudo tee "$root/check/fixture" >/dev/null
sudo chattr +a "$root/check/fixture"
setpriv --no-new-privs target/linux-client "$root" denials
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
sed 's/"filesystem.file.read"/"filesystem.file.read", "system.command.run"/' "$root/config.toml" | sudo tee "$root/command.toml" >/dev/null
sudo tee -a "$root/command.toml" >/dev/null <<'TOML'

[modules.common.commands.check]
executable = "/usr/bin/dash"
working_directory = "/usr/bin"
args = ["-c", "printf private-test-marker-8923"]
timeout_secs = 5
TOML
target/linux-client "$root" rpc

sudo install -d -m 0755 "$root/shadow"
sudo install -o root -g "$group" -m 0620 /dev/null "$root/shadow/audit.log"
sudo chattr +a "$root/shadow/audit.log"
export SUSTAINER_TEST_LOG_ROOT="$root/logs"
cargo test --locked -p mcp-logging deployed_identity_date_and_storage_faults -- --ignored
test ! -s "$root/shadow/audit.log"
test "$before" = "$(stat -Lc '%d:%i' "$root/logs")"
echo 'Protected identity, date and storage simulations verified.'

cargo test --locked -p sustainer-mcp-server --features settings --bin sustainer-settings
echo 'Settings editor round trip and protected file rejection verified.'

# Exercise the release process over real stdio with a disposable two-file Python fixture.
sudo install -d -o "$(id -un)" -g "$group" -m 0700 "$root/project"
sed -e 's/^functions = .*/functions = ["filesystem.project.create_file", "filesystem.file.read_lines", "filesystem.file.replace", "terminal.session.create", "terminal.directory.set", "terminal.command.execute", "terminal.session.close", "transfer.download.chunk"]/' "$root/config.toml" | sudo tee "$root/python.toml" >/dev/null
sudo tee -a "$root/python.toml" >/dev/null <<TOML
workspace_root = '$root/project'
isolated_terminal = true
[modules.common.terminal_shells]
sh = '/usr/bin/dash'
TOML
sudo chmod 0644 "$root/python.toml"
SUSTAINER_TEST_CONFIG="$root/python.toml" cargo test --release --locked -p sustainer-mcp-server --test workstation deployed_python_project -- --ignored
test "$(cat "$root/project/smoke/count.txt")" = '2'
test "$before" = "$(stat -Lc '%d:%i' "$root/logs")"
if sudo grep -qF 'parts.refs' "$root"/logs/*.log; then exit 1; fi
echo 'Python red, preview, edit, green and download verified over release stdio.'

# Run bounded workloads over in-memory MCP and a separate real read-only deployment.
cargo test --release --locked -p sustainer-mcp-server --bin sustainer-mcp-server stress_ -- --ignored --nocapture --test-threads=1
count_terminals() {
    sudo grep -Fc '"event":"TERMINAL"' "$root/logs/audit.log"
}
prior=$(count_terminals)
SUSTAINER_TEST_CONFIG="$root/config.toml" cargo test --release --locked -p sustainer-mcp-server --test workstation deployed_task_stress -- --ignored --nocapture
test "$(( $(count_terminals) - prior ))" = 1025
test "$before" = "$(stat -Lc '%d:%i' "$root/logs")"
echo 'Protected stress verified 1025 terminal audit records and the same log directory.'
