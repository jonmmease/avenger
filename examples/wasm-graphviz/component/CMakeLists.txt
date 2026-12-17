cmake_minimum_required(VERSION 3.24)
project(graphviz LANGUAGES C)
find_package(graphviz-dot CONFIG REQUIRED)
find_program(WIT_BINDGEN NAMES wit-bindgen REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(gen "${CMAKE_CURRENT_BINARY_DIR}/gen")
set(wit "${CMAKE_CURRENT_SOURCE_DIR}/graph.wit")
add_custom_command(
  OUTPUT "${gen}/graph.h" "${gen}/graph.c" "${gen}/graph_component_type.o"
  COMMAND "${WIT_BINDGEN}" c --world graph --out-dir "${gen}" "${wit}"
  DEPENDS "${wit}" "${WIT_BINDGEN}"
  VERBATIM)
add_executable(functions functions.c "${gen}/graph.h" "${gen}/graph.c" "${gen}/graph_component_type.o")
target_include_directories(functions PRIVATE "${CMAKE_CURRENT_BINARY_DIR}")
target_link_libraries(functions PRIVATE graphviz-dot::graphviz-dot)
target_link_options(functions PRIVATE -mexec-model=reactor -Wl,--fatal-warnings,--export-memory,-z,stack-size=4194304,--strip-all,--gc-sections)
set_target_properties(functions PROPERTIES SUFFIX ".wasm")
include(FinishComponent.cmake)
finish_component(functions graphviz VIRTUALIZE)
