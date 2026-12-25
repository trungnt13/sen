/* V8 archives built without patches/v8_icu_missing_data_callback.patch lack this function.
 * The linker then uses this definition, which loads all language data at startup. */
#include <stdint.h>

typedef int8_t (*icu_loader)(const char *name);

#ifdef _MSC_VER
#pragma comment(linker, "/alternatename:udata_setMissingDataCallback=codex_icu_load_all")
void codex_icu_load_all(icu_loader load) {
#else
__attribute__((weak)) void udata_setMissingDataCallback(icu_loader load) {
#endif
  load(0);
}
