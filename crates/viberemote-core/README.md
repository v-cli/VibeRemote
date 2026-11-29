# viberemote-core

The domain library behind [VibeRemote](https://github.com/v-cli/VibeRemote). It covers directory pairing, sync policy, plans, recovery, and controlled Git operations. Install `viberemote` for the CLI; users do not need to install this library separately. This crate does not replace the shared `vibe-core` library.

Requires Rust 1.90 or later. This is an alpha release. The Rust API, on-disk format, and CLI Protocol 2.0 are separate contracts. For a process boundary, invoke `vr`; to link the library directly, pin a tested version such as `viberemote-core = "=0.2.0-alpha.6"`. Enable `test-hooks` only for isolated testing.

See the VibeRemote project for platform support and write restrictions. Licensed under Apache-2.0.
