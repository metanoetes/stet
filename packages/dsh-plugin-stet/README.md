# dsh-plugin-stet

WP0 scaffold for the first and only active head in the DSH-first build. WP3 adds the DeepSeek Harness
GUI plugin and pins its tested DSH version. It consumes `@stet/pulse` and the typed host port of
`stet-vault`; it never opens the vault directly.

Settled posts render as Markdown. Only the active composer mounts CodeMirror 6, Automerge, and the
pulse sensor.
