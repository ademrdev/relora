## What

<!-- One logical change. Link the issue/discussion if any. -->

## Why

<!-- Problem this solves. -->

## Checklist

- [ ] Tests added/updated (bug fixes include a regression test)
- [ ] `cargo fmt --all --check` clean
- [ ] `cargo clippy --workspace --all-targets --all-features -- -D warnings` clean
- [ ] Tests pass (all-features and no-default-features)
- [ ] Public API documented; rustdoc warnings clean
- [ ] `CHANGELOG.md` updated under Unreleased (user-visible changes)
- [ ] No `unwrap`/`expect`/`panic!` in library code
