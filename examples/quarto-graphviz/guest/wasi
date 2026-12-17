{% set sdk = os.environ["WASI_SDK_PATH"] | replace('\\', '/') %}
[settings]
os=WASI
arch=wasm
compiler=clang
compiler.version=23
build_type=Release

[conf]
tools.cmake.cmaketoolchain:user_toolchain=["{{ sdk }}/share/cmake/wasi-sdk-p2.cmake"]
tools.cmake.cmaketoolchain:generator=Ninja
tools.build:jobs=4
tools.build:compiler_executables={"c":"{{ sdk }}/bin/wasm32-wasip2-clang","cpp":"{{ sdk }}/bin/wasm32-wasip2-clang++"}
user.avenger:wasi_sdk=35.0-p2
tools.info.package_id:confs=["tools.build:cflags", "user.avenger:wasi_sdk"]
