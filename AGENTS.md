# Agent Instructions

This project uses **bd** (beads) for issue tracking. Run `bd onboard` to get started.

## Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --status in_progress  # Claim work
bd close <id>         # Complete work
bd sync               # Sync with git
```

## Local `zk` build and deploy

After a verified change that affects the installed `zk` CLI, delegate the local
build, install, and smoke test to `g`. Reuse the commissioning session's `g`
child via its returned `sessionID`; in a new parent session, start one `g` for
this role and retain its handle. This is a handoff after an update, not a
watcher or a job for documentation-only changes.

Give `g` the intended source revision and relevant checks. Have it identify
the operator's existing `zk` on `PATH`, build before replacing it, use the
established local install path without elevation, and verify the installed
command. Ask for the installed path, revision, checks, and rollback location
if applicable. Don't restart services, modify the compositor or desktop
configuration, or publish upstream as part of this handoff.

## Landing the Plane (Session Completion)

**When ending a work session**, you MUST complete ALL steps below. Work is NOT complete until `git push` succeeds.

**MANDATORY WORKFLOW:**

1. **File issues for remaining work** - Create issues for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **PUSH TO REMOTE** - This is MANDATORY:
   ```bash
   git pull --rebase
   bd sync
   git push
   git status  # MUST show "up to date with origin"
   ```
5. **Clean up** - Clear stashes, prune remote branches
6. **Verify** - All changes committed AND pushed
7. **Hand off** - Provide context for next session

**CRITICAL RULES:**
- Work is NOT complete until `git push` succeeds
- NEVER stop before pushing - that leaves work stranded locally
- NEVER say "ready to push when you are" - YOU must push
- If push fails, resolve and retry until it succeeds
