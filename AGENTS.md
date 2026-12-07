# RapidCap - agent rules

## Where files go
- Cargo builds on the Windows PC go to `D:\rapidcap-work\target` (set in `.cargo/config.toml`; `scripts/verify.ps1` and `scripts/package.ps1` read it). On the Mac and in CI the target stays in the repo's git-ignored `target/`.
- Create nothing outside the repo and `D:\rapidcap-work\`. No `D:\build\`, `C:\work\`, `~/work` or files in `%TEMP%` left behind.
- Release worktrees go under `D:\rapidcap-work\` and are removed with `git worktree remove` right after the release.
- Owner-only notes and reports go in `owner-pages/` (excluded in `.git/info/exclude`).
- When a task ends: delete your scratch scripts, test captures, scheduled tasks and `target/debug`; keep only the latest release build.

## Testing on the PC
- Check that no game runs before any cargo build or UI test.
- Agent shells run in session 0 (no desktop). Run UI tests in the owner's session through a one-shot `schtasks /IT` task, only when the owner has been idle for 2+ minutes, then delete the task.
