# Contract schemas

These 11 JSON Schema 2020-12 files are vendored from [mike-reese/telos-contracts](https://github.com/mike-reese/telos-contracts) at tag `v0.18.0`.

`build.rs` embeds every `*.schema.json` file in the directory named by `CONTRACT_SCHEMAS`. `.cargo/config.toml` sets `CONTRACT_SCHEMAS` to this directory with `relative = true`, so local and CI builds work with no extra setup. You can override `CONTRACT_SCHEMAS` in your environment to build against another schema directory.

## Refreshing the schemas

To update these files to a new `telos-contracts` tag, copy `schemas/*.schema.json` from that tag into this directory and run `cargo test`.

```sh
git clone --depth 1 --branch v0.18.0 https://github.com/mike-reese/telos-contracts.git /tmp/telos-contracts
cp /tmp/telos-contracts/schemas/*.schema.json schemas/
rm -rf /tmp/telos-contracts
cargo test
```
