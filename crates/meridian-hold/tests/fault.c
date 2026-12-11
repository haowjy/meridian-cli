// Interpose only the inherited run-log fd. Neither test clocks nor fault switches
// belong in a binary whose startup order is itself the property under test.
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifdef __APPLE__
static ssize_t fault_write(int fd, const void *buf, size_t n);
__attribute__((used, section("__DATA,__interpose")))
static const void *interpose[] = { (void *)fault_write, (void *)write };
#define REAL_WRITE write
#else
#define fault_write write
#define REAL_WRITE ((ssize_t(*)(int,const void*,size_t))dlsym(RTLD_NEXT,"write"))
#endif

ssize_t fault_write(int fd, const void *buf, size_t n) {
    const char *value = getenv("HOLD_TEST_FD");
    const char *flag = getenv("HOLD_TEST_FLAG");
    if (!value || fd != atoi(value) || !flag || access(flag,F_OK))
        return REAL_WRITE(fd,buf,n);
    const char *mode = getenv("HOLD_TEST_FAULT");
    if (!strcmp(mode,"exit-full")) {
        static int blocked;
        if (blocked) {errno=ENOSPC; return -1;}
        if (n==19 && !memcmp(buf,"code 23 group clean",19)) {
            blocked=1;
            return REAL_WRITE(fd,buf,2);
        }
    } else if (!strcmp(mode,"full")) {
        off_t left = 4096 - lseek(fd,0,SEEK_CUR);
        if (left <= 0) { errno = ENOSPC; return -1; }
        if ((size_t)left < n) n = (size_t)left;
    } else if (!strcmp(mode,"torn") || (n == 3 && !memcmp(buf,"\t!\n",3))) {
        ssize_t count = REAL_WRITE(fd,buf,!strcmp(mode,"torn") ? 1 : n);
        raise(SIGSTOP);
        return count;
    }
    return REAL_WRITE(fd,buf,n);
}
