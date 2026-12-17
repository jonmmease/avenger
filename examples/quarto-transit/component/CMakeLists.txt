cmake_minimum_required(VERSION 3.24)
project(geometry LANGUAGES C CXX)
set(CMAKE_C_STANDARD 17)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

find_program(WIT_BINDGEN NAMES wit-bindgen REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(gen "${CMAKE_CURRENT_BINARY_DIR}/gen")
set(wit "${CMAKE_CURRENT_SOURCE_DIR}/api.wit")
add_custom_command(
    OUTPUT "${gen}/functions.h" "${gen}/functions.c" "${gen}/functions_component_type.o"
    COMMAND "${WIT_BINDGEN}" c --world functions --out-dir "${gen}" "${wit}"
    DEPENDS "${wit}" "${WIT_BINDGEN}"
    VERBATIM)
add_executable(functions functions.cpp "${gen}/functions.h" "${gen}/functions.c" "${gen}/functions_component_type.o")
target_include_directories(functions PRIVATE "${gen}")
set_target_properties(functions PROPERTIES SUFFIX ".wasm")
target_link_options(functions PRIVATE -mexec-model=reactor
    -Wl,--export-memory,--strip-all,--gc-sections)
set(eh "${WASI_SDK_PREFIX}/share/wasi-sysroot/lib/wasm32-wasip2/eh")
if(NOT EXISTS "${eh}/libunwind.a")
    message(FATAL_ERROR "Expected the WASI SDK Preview 2 exception libraries in ${eh}")
endif()
target_compile_options(functions PRIVATE $<$<COMPILE_LANGUAGE:CXX>:-fwasm-exceptions>)
target_link_options(functions PRIVATE -fwasm-exceptions "-L${eh}" -lunwind)

set(CONAN_GENERATORS "${CMAKE_CURRENT_BINARY_DIR}" CACHE PATH "Conan generators")
if(NOT EXISTS "${CONAN_GENERATORS}/conan_toolchain.cmake")
    message(FATAL_ERROR "Run conan install and set CONAN_GENERATORS")
endif()
if(EXISTS "${CONAN_GENERATORS}/conandeps_legacy.cmake")
    include("${CONAN_GENERATORS}/conandeps_legacy.cmake")
    if(CONANDEPS_LEGACY)
        target_link_libraries(functions PRIVATE ${CONANDEPS_LEGACY})
    endif()
endif()

include(FinishComponent.cmake)
finish_component(functions geometry VIRTUALIZE)
