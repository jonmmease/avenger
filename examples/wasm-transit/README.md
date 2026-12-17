# Area near a transit stop

[The report](coverage.av.qmd) uses two exports from the same C++ component. `stop_coverage` merges the distinct stop coordinates before computing one Clipper2 union per group. This keeps rounding independent of how the query split its batches. `covered_fraction` intersects each district with the result. All coordinates are integer centimetres. A regular 32-sided polygon approximates each disk.

The report materializes the coverage mask and district fractions as tables. Changing either line or the distance changes the inputs. The map shows the same scale along both dimensions. Clearing both lines should leave every neighborhood at zero. The stops at the interchange have identical coordinates.

Run `avenger check --run --allow-wasm coverage.av.qmd` after reviewing the project. For Quarto set `AVENGER_ALLOW_WASM=1` when rendering. The component in `functions/` is ready to use.

When publishing to a separate output directory, include these resources under `project` in `_quarto.yml`.

```yaml
project:
  resources:
    - "_avenger/**"
```

## Rebuild the component

Install Conan 2.35, CMake, wit-bindgen 0.62.0, WASI SDK 35 and wasi-virt. Set `WASI_SDK_PATH` to the SDK location. In a new shell run the following commands from this example directory.

```sh
cd component
export CONAN_HOME="$PWD/.conan2"
mkdir "$CONAN_HOME"
cp settings_user.yml "$CONAN_HOME/"
conan profile detect
conan install . -pr:h ./conan-wasi.profile -pr:b default --build=missing -of build \
  -c:h tools.cmake.cmaketoolchain:user_presets= --lockfile=conan.lock
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_TOOLCHAIN_FILE="$PWD/build/conan_toolchain.cmake" \
  -DCONAN_GENERATORS="$PWD/build"
cmake --build build --config Release
avenger wasm check build/dist/geometry.wasm
cp build/dist/geometry.wasm ../functions/
```

The `conan-wasi.profile` file includes `<iterator>` for Clipper2 2.0.1 because its header uses `std::back_inserter`. The component uses standard WebAssembly exception handling. Its CMake build generates the WIT bindings and runs WASI Virt after linking.
