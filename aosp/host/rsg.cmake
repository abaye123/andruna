# frameworks/rs: rsg-generator (cc_binary_host "rsg-generator"), which
# writes RenderScript's API sources (rsgApi*.cpp, rsgApi*.h) from rs.spec
# and rsg.spec for libRS_internal in the framework stage (ADR 0222).
# Soong's lex rule: flex -o <c> spec.l. ANDRUNA selects the patch of
# patches/frameworks/rs that opens its files without the "e" mode letter,
# which the Windows C library rejects.
set(_d "${AOSP}/frameworks/rs")
set(_gen "${CMAKE_CURRENT_BINARY_DIR}/gen/rsg")
file(MAKE_DIRECTORY "${_gen}")

add_custom_command(
  OUTPUT "${_gen}/spec.c"
  COMMAND "${ANDRUNA_FLEX}" "-o${_gen}/spec.c" "${_d}/spec.l"
  DEPENDS "${_d}/spec.l"
  COMMENT "flex spec.l"
  VERBATIM)

add_executable(rsg-generator "${_d}/rsg_generator.c" "${_gen}/spec.c")
target_include_directories(rsg-generator PRIVATE "${_d}")
target_compile_definitions(rsg-generator PRIVATE ANDRUNA)
target_link_libraries(rsg-generator PRIVATE host_defaults)
