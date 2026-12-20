@echo off
:: Pre-commit hook: run the same checks CI runs so a bad commit never reaches the remote.
echo Running cargo fmt --check --all ...
cargo fmt --check --all || goto :error

echo Running cargo clippy --all-targets --all-features -- -D warnings ...
cargo clippy --all-targets --all-features -- -D warnings || goto :error

echo Pre-commit checks passed.
exit /b 0

:error
echo Pre-commit checks failed. Commit aborted. >&2
exit /b 1
