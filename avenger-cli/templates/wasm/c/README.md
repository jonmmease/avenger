# A C function for Avenger

Install Make and unpack [WASI SDK 29](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-29).
On macOS or Linux, set `WASI_SDK_PATH` to the unpacked directory.
Run these commands here with Avenger on your PATH.

```sh
make
avenger check example.av.sql
avenger query --allow-wasm -f example.av.sql
```

The query squares a batch of three values and returns 9, NULL and 4.
Edit `function.c` to change the computation. Keep the types in
`AV_FUNCTION` and `example.av.sql` in sync. Run `make` again.
The build validates the new module before replacing `function.wasm`.
Use `make check` to inspect an existing module.

The linker omits startup code. A library with constructors needs a reactor
initializer. Avenger accepts no host imports, including standard output.
Use `av_error` for a diagnostic. Inputs are borrowed for one call.
Return heap-backed arrays. Avenger discards the instance after each call.

Commit the sources, the header with its license, and the validated module.
Readers need only the Avenger project and module. Execute only trusted code.
