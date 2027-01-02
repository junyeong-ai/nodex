---
name: release
description: Releases a nodex version - choosing it, bumping every site, gating, tagging, publishing and verifying what shipped. Use before changing the version in Cargo.toml, creating or pushing a v* tag, or editing a GitHub release of this repository.
---

# Release nodex

A pushed `v*` tag publishes to users, and a published archive cannot be recalled.
Push to `main` and push the tag only when the person releasing has approved this version.

1. **Review.** Someone who wrote none of it, a fresh agent included, reads the diff since
   the last tag and runs each changed command on a practice project with the checks it
   touches switched on, asking what wrong state now passes in silence: the tests expect
   what the author expected. They also follow every published instruction about a changed
   command, old ones too, with the fault it guards against in place. A fix made to a
   finding goes back to them.
2. **Version.** `cargo build --release --bin contract-gate`, then run it on four
   files in this order: the previous release's `nodex-envelope-schema-v<previous>.json`,
   this tree's `nodex export envelope-schema`, the previous
   `nodex-commands-v<previous>.json`, this tree's `nodex export commands`. A non-empty
   `breaking` or `additive` list is a minor bump. So is an incompatible change neither
   manifest shows: an exit code, a default, an accepted value, flags that combine, what a
   field means. Otherwise a patch.
3. **Bump.** Start from the files of the previous `chore: release` commit, then search
   the tree, `.claude` included, for the old version, and on a minor bump for its
   `X.Y`, which the version pins in the documents name. Rebuild, export again, and the
   gate must answer `"verdict": "pass"`.
4. **Gate.** `./scripts/check.sh` ends on the green banner.
5. **Publish.** Commit `chore: release X.Y.Z`, create the annotated tag `vX.Y.Z`, push
   `main`, and wait for CI and Lint to pass on that commit: the multi-OS tests run only
   there. Then push the tag. Re-run a Release that failed after creating the release
   with `gh run rerun <run-id> --failed`; it uploads over the existing one.
6. **Notes.** Replace the generated notes (`gh release edit vX.Y.Z --notes-file …`) with
   what changed for users, a `## Compatibility` section naming each change a consumer
   must act on and how, and the validation that ran. README's Upgrading section sends
   readers to `## Compatibility`.
7. **Verify.** CI, Lint and Release passed, the install test included. The release lists
   every platform archive with its `.sha256`, `SHA256SUMS.txt`, both manifests and the
   skill tarball. One downloaded archive matches both checksums and its binary prints
   the version.
