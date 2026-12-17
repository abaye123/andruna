# Runs rsg-generator as Soong's gensrcs rule does
# (`cat rs.spec rsg.spec | rsg-generator <in> <out>`), without a shell:
#
#   cmake -DRSG=<rsg-generator> -DSPEC1=<rs.spec> -DSPEC2=<rsg.spec>
#         -DIN=<file>.<ext>_rsg -DOUT=<file>.<ext> -P rsg_run.cmake
#
# The two specifications are joined into <out>.spec, which becomes the
# generator's standard input.

foreach(v RSG SPEC1 SPEC2 IN OUT)
  if(NOT DEFINED ${v})
    message(FATAL_ERROR "rsg_run.cmake: ${v} is not set")
  endif()
endforeach()

file(READ "${SPEC1}" _a)
file(READ "${SPEC2}" _b)
file(WRITE "${OUT}.spec" "${_a}${_b}")
execute_process(
  COMMAND "${RSG}" "${IN}" "${OUT}"
  INPUT_FILE "${OUT}.spec"
  RESULT_VARIABLE _rc)
if(NOT _rc EQUAL 0 OR NOT EXISTS "${OUT}")
  message(FATAL_ERROR "rsg-generator failed (${_rc}) for ${IN}")
endif()
