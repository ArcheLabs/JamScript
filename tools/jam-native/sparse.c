#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

// Linux x86_64 only. Keep the container memory limit and all protection flags.
void *mmap(void *p, size_t n, int prot, int flags, int fd, off_t offset) {
    if (!p && n == (1UL << 32) && prot == (PROT_READ | PROT_WRITE) &&
        flags == (MAP_SHARED | MAP_ANONYMOUS) && fd == -1 && !offset)
        flags |= MAP_NORESERVE;
    return (void *)syscall(SYS_mmap, p, n, prot, flags, fd, offset);
}
extern __typeof(mmap) mmap64 __attribute__((alias("mmap")));
