# Nodex

`./scripts/check.sh` ends on the green banner before every push.

A rule lives where it is broken, as a type, a test or the rustdoc there. These have no
such place, and nothing fails when one is missed:

- What could differ between projects is declared in `nodex.toml`, and a value the loader
  accepts is one the runtime obeys. Refuse at load what would otherwise be ignored: a lock
  that loads and holds nothing reads as a green gate.
- One question, one function. A second derivation agrees until the first one changes.
- Documents are written through `mutate` and `path_guard`. `std::fs::write` on a project
  path can follow a symlink out of the project or replace a locked record.
- A renamed key, flag or code leaves no alias; the release notes carry the migration.
- A config key is documented where a user meets it: the `nodex init` template, or
  `.claude/skills/nodex/reference/config.md` for what the template does not show.
- `.claude/skills/nodex` ships to agents that have the binary, so it says only what
  `--help`, an error and the published schemas do not. Check it against the binary built
  here; the one on `PATH` may be another release.
- An instruction we publish, in the README, the skill, `--help`, a config comment or the
  advice of an error, is checked by following it with the fault it guards against in
  place, and again on a healthy project. That it runs shows nothing: a gate with nothing
  to refuse passes too.
- `README.md` and `README.ko.md` say the same.

A review finding is fixed in the change when a realistic history or a CI default
(`actions/checkout` fetches one commit) reproduces it as a bypass, data loss, a crash or a
false positive. Report the rest with its reproduction instead of widening the change.
