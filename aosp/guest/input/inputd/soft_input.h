/*
 * What Android does with the on-screen keyboard when a window or an editor
 * takes the focus (WindowManager.LayoutParams.softInputMode), without a
 * request of the app: the rules of the framework's
 * ImeVisibilityStateComputer.computeState and
 * InputMethodUtils.isSoftInputModeStateVisibleAllowed, on a large screen
 * (Andruna's display is a PC's). One is left out: a keyboard the user left
 * open is not opened again when its window comes back
 * (docs/plan/quality-debt.md). No Android types, so the rules stand alone.
 */
#pragma once

#include <stdint.h>

namespace soft_input {

enum class Do { kNothing, kShow, kHide };

// InputMethodDebug's StartInputFlags.
constexpr int32_t kViewHasFocus = 1;
constexpr int32_t kIsTextEditor = 1 << 1;
constexpr int32_t kWindowGainedFocus = 1 << 3;

// WindowManager.LayoutParams.
constexpr int32_t kMaskState = 0x0f;
constexpr int32_t kStateUnspecified = 0;
constexpr int32_t kStateVisible = 4;
constexpr int32_t kStateAlwaysVisible = 5;
constexpr int32_t kForwardNavigation = 0x100;
constexpr int32_t kNotFocusable = 0x00000008;
constexpr int32_t kAltFocusableIm = 0x00020000;

struct Start {
    int32_t startInputFlags;
    int32_t softInputMode;
    int32_t windowFlags;
    int32_t targetSdkVersion;
    // The window asks for the keyboard already.
    bool requestedVisible;
    // Another window than the last one that started input.
    bool windowChanged;
};

// LayoutParams.mayUseInputMethod.
inline bool mayUseInputMethod(int32_t windowFlags) {
    const int32_t f = windowFlags & (kNotFocusable | kAltFocusableIm);
    return f == 0 || f == (kNotFocusable | kAltFocusableIm);
}

inline Do decide(const Start& s) {
    const bool editor = (s.startInputFlags & kIsTextEditor) != 0;
    const bool gainedFocus = (s.startInputFlags & kWindowGainedFocus) != 0;
    // Another editor of the same window: only input starts again.
    if (!s.windowChanged && editor) return Do::kNothing;
    const bool forward = (s.softInputMode & kForwardNavigation) != 0;
    const bool allowVisible = s.targetSdkVersion < 28 ||
            ((s.startInputFlags & kViewHasFocus) != 0 && editor);
    switch (s.softInputMode & kMaskState) {
        case kStateUnspecified:
            if (s.windowChanged && !editor) {
                if (mayUseInputMethod(s.windowFlags)) return Do::kHide;
            } else if (editor && forward) {
                return Do::kShow;
            }
            break;
        case kStateVisible:
            if (forward && allowVisible) return Do::kShow;
            break;
        case kStateAlwaysVisible:
            if (allowVisible && s.windowChanged) return Do::kShow;
            break;
        default:  // unchanged, hidden, always hidden: nothing to do
            break;
    }
    if (gainedFocus && !editor && (!s.windowChanged || s.requestedVisible)) return Do::kHide;
    return Do::kNothing;
}

}  // namespace soft_input
