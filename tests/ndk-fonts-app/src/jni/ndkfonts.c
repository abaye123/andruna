// The system fonts of the NDK's libandroid (android/system_fonts.h,
// android/font_matcher.h, android/font.h), and its permission check.
#include <android/font.h>
#include <android/font_matcher.h>
#include <android/permission_manager.h>
#include <android/system_fonts.h>
#include <jni.h>
#include <stdio.h>
#include <string.h>

#define NATIVE(ret, name) JNIEXPORT ret JNICALL Java_org_andruna_ndkfonts_MainActivity_##name

// "path#index", as MainActivity writes a font of Java's.
static void name_of(const AFont* f, char* out, size_t size) {
  snprintf(out, size, "%s#%zu", AFont_getFontFilePath(f), AFont_getCollectionIndex(f));
}

// Every font of the system, one per line.
NATIVE(jstring, listed)(JNIEnv* env, jclass cls) {
  (void)cls;
  static char out[65536];
  size_t n = 0;
  ASystemFontIterator* it = ASystemFontIterator_open();
  AFont* f;
  while (it != NULL && (f = ASystemFontIterator_next(it)) != NULL) {
    char name[1024];
    name_of(f, name, sizeof(name));
    n += (size_t)snprintf(out + n, sizeof(out) - n, "%s\n", name);
    AFont_close(f);
    if (n >= sizeof(out)) break;
  }
  ASystemFontIterator_close(it);
  return (*env)->NewStringUTF(env, out);
}

// The font for `text` in a family, and how much of the text it is for.
NATIVE(jstring, match)(JNIEnv* env, jclass cls, jstring family, jint weight, jstring text) {
  (void)cls;
  const char* name = (*env)->GetStringUTFChars(env, family, NULL);
  const jchar* chars = (*env)->GetStringChars(env, text, NULL);
  AFontMatcher* m = AFontMatcher_create();
  AFontMatcher_setStyle(m, (uint16_t)weight, false);
  AFontMatcher_setLocales(m, "en-US,he-IL");
  AFontMatcher_setFamilyVariant(m, AFAMILY_VARIANT_DEFAULT);
  uint32_t run = 0;
  AFont* f = AFontMatcher_match(m, name, chars, (uint32_t)(*env)->GetStringLength(env, text), &run);
  char out[1200] = "none";
  if (f != NULL) {
    char path[1024];
    name_of(f, path, sizeof(path));
    float wght = 0;
    for (uint32_t i = 0; i < AFont_getAxisCount(f); i++) {
      if (AFont_getAxisTag(f, i) == 0x77676874) wght = AFont_getAxisValue(f, i);
    }
    // A variable font has its weight on an axis too.
    bool same = wght == 0 || (int)wght == AFont_getWeight(f);
    snprintf(out, sizeof(out), "%s %d%s%s %u", path, AFont_getWeight(f),
             AFont_isItalic(f) ? " italic" : "", same ? "" : " other axis", run);
    AFont_close(f);
  }
  AFontMatcher_destroy(m);
  (*env)->ReleaseStringChars(env, text, chars);
  (*env)->ReleaseStringUTFChars(env, family, name);
  return (*env)->NewStringUTF(env, out);
}

// "status result" of a permission of a process.
NATIVE(jstring, permission)(JNIEnv* env, jclass cls, jstring name, jint pid, jint uid) {
  (void)cls;
  const char* p = (*env)->GetStringUTFChars(env, name, NULL);
  int32_t result = 7;
  int32_t status = APermissionManager_checkPermission(p, pid, (uid_t)uid, &result);
  (*env)->ReleaseStringUTFChars(env, name, p);
  char out[64];
  snprintf(out, sizeof(out), "%d %d", status, result);
  return (*env)->NewStringUTF(env, out);
}
