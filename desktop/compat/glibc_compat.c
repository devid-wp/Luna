/*
 * Сумісність зі старішою glibc (лише Linux x86_64, glibc).
 *
 * Свіжа glibc (2.43) додала нові версії atan2f, acosf і log10f, а 2.35 — hypotf.
 * Компонувальник прив'язує виклики до найновішої версії, тож без цього файлу
 * Luna, зібрана на новій системі, не запускалась би на старіших (Ubuntu 22.04,
 * Debian 12). Тут виклики спрямовуються на базові версії GLIBC_2.2.5, які є
 * в кожній glibc для x86_64. Підключається ключем компонувальника
 * `--wrap=<функція>` (див. build.rs). Різниця між версіями — лише в останньому
 * біті точності, для інтерфейсу вона непомітна.
 */

__asm__(".symver luna_compat_atan2f, atan2f@GLIBC_2.2.5");
__asm__(".symver luna_compat_acosf, acosf@GLIBC_2.2.5");
__asm__(".symver luna_compat_hypotf, hypotf@GLIBC_2.2.5");
__asm__(".symver luna_compat_log10f, log10f@GLIBC_2.2.5");

float luna_compat_atan2f(float y, float x);
float luna_compat_acosf(float x);
float luna_compat_hypotf(float x, float y);
float luna_compat_log10f(float x);

float __wrap_atan2f(float y, float x) { return luna_compat_atan2f(y, x); }
float __wrap_acosf(float x) { return luna_compat_acosf(x); }
float __wrap_hypotf(float x, float y) { return luna_compat_hypotf(x, y); }
float __wrap_log10f(float x) { return luna_compat_log10f(x); }
