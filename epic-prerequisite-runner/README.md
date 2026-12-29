# Epic prerequisite supervisor

A small Windows program that runs an Epic game's prerequisite installer inside
the game's Proton prefix. It gets no Epic credentials. Its one argument is the
Windows path of a UTF-8 JSON request; `tests/protocol.rs` shows the fields and
what is refused. `--probe` alone does nothing and exits zero, to set up Proton.

`kind` is `exe`, `msi` (run through the system's `msiexec.exe /i`) or `reboot`
(`wineboot.exe -r`). There is no shell and no caller-chosen reboot command.

The installer joins a job before it can start children. The result is written
once the whole job has ended, and holds the installer's full exit code. A zero
exit of this program only means the result was written. Killing it kills the
job and writes nothing.

To build it on Linux, install the Rust `x86_64-pc-windows-gnu` target and
`gcc-mingw-w64-x86-64`, then run `tools/package/build-epic-prerequisite-runner.sh`.
