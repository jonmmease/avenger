# Component fixtures

The Rust guest exports batch, partition and grouped functions. The C++ guest
shares a type across two interfaces and catches a Wasm exception. Its
internal WASI adapter supplies the runtime imports. The lists guest
reverses a list of each element type that a host can pass as a typed
list, and three lists at once in a record. No guest needs host services.

Run these commands from this directory. The reference build used Rust
1.96.0 with the wasm32-unknown-unknown target, WASI SDK 35, wit-bindgen
0.62.0, CMake 3.31, Ninja and WASI Virt at
`5b0c24a48302e45babbb7cf0c4bbaf01c9d1de49` with its default optimizer.
Set `WASI_SDK_PATH` and put the host tools on PATH.

```sh
(cd rust && cargo build --locked --release --target-dir target)
cp rust/target/wasm32-unknown-unknown/release/demo.wasm demo.wasm
(cd lists && cargo build --locked --release --target-dir target)
cp lists/target/wasm32-unknown-unknown/release/lists.wasm lists.wasm
cmake -S cpp -B cpp/build -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_TOOLCHAIN_FILE="$WASI_SDK_PATH/share/cmake/wasi-sdk-p2.cmake"
cmake --build cpp/build
cp cpp/build/closed.wasm closed.wasm
```
