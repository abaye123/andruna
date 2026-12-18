# Runs rsg-generator as Soong's gensrcs rule does
# (`cat rs.spec rsg.spec | rsg-generator <in> <out>`), without a shell:
#
#   cmake -DRSG=<rsg-generator> -DSPEC1=<rs.spec> -DSPEC2=<rsg.spec>
#         -DRSG_IN=<file>.<ext>_rsg -DRSG_OUT=<file>.<ext> -P rsg_run.cmake
#
# The two specifications are joined into <out>.spec, which becomes the
# generator's standard input.

foreach(v RSG SPEC1 SPEC2 RSG_IN RSG_OUT)
  if(NOT DEFINED ${v})
    message(FATAL_ERROR "rsg_run.cmake: ${v} is not set")
  endif()
endforeach()

file(READ "${SPEC1}" _a)
file(READ "${SPEC2}" _b)
file(WRITE "${RSG_OUT}.spec" "${_a}${_b}")
execute_process(
  COMMAND "${RSG}" "${RSG_IN}" "${RSG_OUT}"
  INPUT_FILE "${RSG_OUT}.spec"
  RESULT_VARIABLE _rc)
if(NOT _rc EQUAL 0 OR NOT EXISTS "${RSG_OUT}")
  message(FATAL_ERROR "rsg-generator failed (${_rc}) for ${RSG_IN}")
endif()
