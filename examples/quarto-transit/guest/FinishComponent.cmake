# Use after linking the WASI SDK Preview 2 reactor.
function(finish_component target name)
  set(final "${CMAKE_CURRENT_BINARY_DIR}/dist/${name}.wasm")
  set(tool "")
  if(ARGC GREATER 3 OR (ARGC EQUAL 3 AND NOT ARGV2 STREQUAL "VIRTUALIZE"))
    message(FATAL_ERROR "Expected finish_component(target name [VIRTUALIZE])")
  endif()
  if(ARGC EQUAL 3)
    find_program(WASI_VIRT NAMES wasi-virt REQUIRED NO_CMAKE_FIND_ROOT_PATH)
    set(finish "${WASI_VIRT}" "$<TARGET_FILE:${target}>" -o "${final}.tmp")
    set(tool "${WASI_VIRT}")
  else()
    set(finish "${CMAKE_COMMAND}" -E copy "$<TARGET_FILE:${target}>" "${final}.tmp")
  endif()
  add_custom_command(OUTPUT "${final}"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${CMAKE_CURRENT_BINARY_DIR}/dist"
    COMMAND "${CMAKE_COMMAND}" -E rm -f "${final}.tmp"
    COMMAND ${finish}
    COMMAND "${CMAKE_COMMAND}" -E rename "${final}.tmp" "${final}"
    DEPENDS ${target} ${tool}
    VERBATIM)
  add_custom_target(component ALL DEPENDS "${final}")
endfunction()
