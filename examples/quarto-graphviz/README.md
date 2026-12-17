# Lay out a release pipeline in C

[The report](pipeline.av.qmd) passes a column of IDs and a column of parent lists to Graphviz dot. The window orders the rows by ID. Its result contains one pair of coordinates for each input row in the same order. Changing a dependency updates the table of positions. Clicking a step only changes the highlight. Each layout uses a fresh instance because Graphviz has global state.

Review the project and run `avenger check --run --allow-wasm pipeline.av.qmd` or `avenger query --allow-wasm -f positions.av.sql`. The latter uses the same node IDs in two independent partitions. To publish the interactive report, set `AVENGER_ALLOW_WASM=1` for Quarto.

When publishing to a separate output directory, include these resources under `project` in `_quarto.yml`.

```yaml
project:
  resources:
    - "_avenger/**"
    - "THIRD_PARTY_NOTICES.txt"
```

## Rebuild

The component is committed. To change it, install Conan 2.35, CMake, wit-bindgen 0.62.0, WASI SDK 35 and wasi-virt. Set `WASI_SDK_PATH` and put the executables on PATH. From this directory, start with a private Conan home.

```sh
cd component
export CONAN_HOME="$PWD/.conan2"
mkdir "$CONAN_HOME"
cp settings_user.yml "$CONAN_HOME/"
conan profile detect
conan export recipe
conan install . -pr:h ./conan-wasi.profile -pr:b default --build=missing -of build \
  -c:h tools.cmake.cmaketoolchain:user_presets= --lockfile=conan.lock
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_TOOLCHAIN_FILE="$PWD/build/conan_toolchain.cmake"
cmake --build build --config Release
avenger wasm check build/dist/graphviz.wasm
cp build/dist/graphviz.wasm ../functions/
```

The [local Conan recipe](component/recipe/conanfile.py) verifies the Graphviz release checksum, builds the static dot plugin and omits diagnostic timing. CMake generates bindings for the graph world and runs WASI Virt. After changing the recipe, export it again and regenerate the lock with `conan lock create . -pr:h ./conan-wasi.profile -pr:b default --build=missing --lockfile=""`. See [third-party notices](THIRD_PARTY_NOTICES.txt).
