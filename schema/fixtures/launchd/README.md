# launchd job fixtures

The exact plists Axon 0.4.1 writes for a user whose home is `/Users/axon`. They were rendered by its Swift
`LaunchAgentConfiguration`, unchanged at `5b47b501`, before that code was replaced by `rust/axon-cli`.

Machines registered by 0.4.1 hold these bytes, so they are a record, not generated output: a change to one
means existing registrations no longer match what `axon daemon install` writes. The accent in
`menu-odd-path` is decomposed because Foundation decomposed paths; the CLI keeps the spelling on disk. `daemon*` and `menu*` are
checked by `rust/axon-cli/src/macos/launchd.rs`, `updater` by `Tests/AxonMenuAppTests/ShellLifecycleTests.swift`.
