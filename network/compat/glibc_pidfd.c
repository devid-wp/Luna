/*
 * Сумісність зі старішою glibc (лише Linux x86_64, glibc).
 *
 * Стандартна бібліотека Rust посилається на pidfd_spawnp і pidfd_getpid
 * (glibc 2.39) як на слабкі символи, але компонувальник однаково записує у файл
 * обов'язкову вимогу версії GLIBC_2.39 — і завантажувач відмовляється запускати
 * Luna на glibc 2.34–2.38 (Ubuntu 22.04, Debian 12, RHEL 9).
 *
 * Тут посилання перенаправлено (`--wrap`, див. build.rs) на обгортки, які
 * шукають справжні функції під час роботи через dlsym. На glibc ≥ 2.39
 * поведінка та сама; на старішій функцій немає — обгортки повертають ENOSYS,
 * і стандартна бібліотека переходить на звичайний fork/exec (так само, як за
 * відсутності слабкого символу). Std використовує їх лише для
 * `CommandExt::create_pidfd`, якого Luna не вмикає.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <spawn.h>
#include <stddef.h>

typedef int (*luna_pidfd_spawnp_fn)(int *, const char *, const posix_spawn_file_actions_t *,
                                    const posix_spawnattr_t *, char *const[], char *const[]);
typedef int (*luna_pidfd_getpid_fn)(int);

int __wrap_pidfd_spawnp(int *pidfd, const char *file, const posix_spawn_file_actions_t *actions,
                        const posix_spawnattr_t *attr, char *const argv[], char *const envp[]) {
    luna_pidfd_spawnp_fn real = (luna_pidfd_spawnp_fn)dlsym(RTLD_DEFAULT, "pidfd_spawnp");
    if (real == NULL) {
        return ENOSYS; /* posix_spawn-сімейство повертає код помилки, а не -1 */
    }
    return real(pidfd, file, actions, attr, argv, envp);
}

int __wrap_pidfd_getpid(int pidfd) {
    luna_pidfd_getpid_fn real = (luna_pidfd_getpid_fn)dlsym(RTLD_DEFAULT, "pidfd_getpid");
    if (real == NULL) {
        errno = ENOSYS;
        return -1;
    }
    return real(pidfd);
}
