# engines

Place compiled `haipa_engine` binaries (or experimental variants) here. Each must implement the `haipa-engine` v1 stdio protocol described in [`../PROTOCOL.md`](../PROTOCOL.md).

The TUI dashboard lists executable, non-hidden files in this directory in its engine selector, sorted by name, and remembers the selected filename in the TUI config.

Relative directory paths resolve against the current working directory; change the `Engines directory` field on the Shared tab in the TUI to point somewhere else. Binaries in this directory are gitignored; only this README is tracked.
