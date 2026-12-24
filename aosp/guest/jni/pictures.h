// The picture functions of libandruna_view.so (../view/andruna_pictures.h),
// which libandroid_runtime opens at start: for the camera and the decoders,
// whose libraries are not linked to it.

#pragma once

#include <dlfcn.h>

#include "../view/andruna_pictures.h"

// The functions, or null in a process without that library.
inline const andruna_picture_functions* pictureFunctions() {
    static const andruna_picture_functions* functions = [] {
        void* view = dlopen("libandruna_view.so", RTLD_NOW | RTLD_NOLOAD);
        auto get = view != nullptr ? reinterpret_cast<decltype(&andruna_view_pictures)>(
                                             dlsym(view, "andruna_view_pictures"))
                                   : nullptr;
        return get != nullptr ? get() : nullptr;
    }();
    return functions;
}
