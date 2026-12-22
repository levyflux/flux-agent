# flux-agent

A lean, self-hosted agent bot runtime in Rust, for one owner on one machine.

> **Unofficial fork.** flux-agent is derived from
> [ZeroClaw](https://github.com/zeroclaw-labs/zeroclaw) v0.9.1. It is not made,
> endorsed or supported by ZeroClaw Labs. "ZeroClaw" is a trademark of ZeroClaw
> Labs and is used here only to say where the code comes from. Please do not
> report flux-agent problems to the upstream project.

## Status

Early work. The code is upstream v0.9.1 with parts removed and a few added:
[NOTICE](NOTICE) lists the changes. Crate, binary and config names have not been
changed yet, and there are no flux-agent releases. Build it from source.

[examples/two-agents.toml](examples/two-agents.toml) is the recommended starting
configuration. One agent reads web pages and cannot act; the other acts and
cannot read pages.

The upstream documentation is kept in [README.upstream.md](README.upstream.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option, the same as upstream. Original copyright and attribution are kept in
[NOTICE](NOTICE), which also records what this fork changed.
