cmake_minimum_required(VERSION 3.24)
project(fixture LANGUAGES C CXX)
find_program(WIT_BINDGEN wit-bindgen REQUIRED NO_CMAKE_FIND_ROOT_PATH)
find_program(WASI_VIRT wasi-virt REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(gen "${CMAKE_CURRENT_BINARY_DIR}/gen")
set(wit "${CMAKE_CURRENT_SOURCE_DIR}/fixture.wit")
add_custom_command(
    OUTPUT "${gen}/fixture.h" "${gen}/fixture.c" "${gen}/fixture_component_type.o"
    COMMAND "${WIT_BINDGEN}" c --world fixture --out-dir "${gen}" "${wit}"
    DEPENDS "${wit}" "${WIT_BINDGEN}" VERBATIM)
add_executable(guest guest.cpp "${gen}/fixture.c" "${gen}/fixture_component_type.o")
target_include_directories(guest PRIVATE "${gen}")
target_compile_options(guest PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:-fwasm-exceptions;-mllvm;-wasm-use-legacy-eh=false>")
target_link_options(guest PRIVATE -mexec-model=reactor -fwasm-exceptions
    "-L$ENV{WASI_SDK_PATH}/share/wasi-sysroot/lib/wasm32-wasip2/eh" -lunwind
    -Wl,--export-memory,--strip-all,--gc-sections)
set_target_properties(guest PROPERTIES SUFFIX ".wasm")
add_custom_command(OUTPUT closed.wasm
    COMMAND "${WASI_VIRT}" "$<TARGET_FILE:guest>" -o closed.wasm
    DEPENDS guest "${WASI_VIRT}" VERBATIM)
add_custom_target(component ALL DEPENDS closed.wasm)
