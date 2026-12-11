// Interpose only the inherited run-log fd. Neither test clocks nor fault switches
// belong in a binary whose startup order is itself the property under test.
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

#ifdef __APPLE__
static int fault_kill(pid_t pid, int sig);
static ssize_t fault_write(int fd, const void *buf, size_t n);
__attribute__((used, section("__DATA,__interpose")))
static const void *interpose[] = { (void *)fault_write, (void *)write, (void *)fault_kill, (void *)kill };
#define REAL_KILL kill
#define REAL_WRITE write
#else
#define fault_kill kill
#define REAL_KILL ((int(*)(pid_t,int))dlsym(RTLD_NEXT,"kill"))
#define fault_write write
#define REAL_WRITE ((ssize_t(*)(int,const void*,size_t))dlsym(RTLD_NEXT,"write"))
#endif

ssize_t fault_write(int fd, const void *buf, size_t n) {
    const char *value = getenv("HOLD_TEST_FD");
    const char *flag = getenv("HOLD_TEST_FLAG");
    if (!value || fd != atoi(value) || !flag || access(flag,F_OK))
        return REAL_WRITE(fd,buf,n);
    const char *mode = getenv("HOLD_TEST_FAULT");
    if (!strcmp(mode,"eio") && n >= 4 && !memcmp(buf,"2 in",4)) {
        errno = EIO;
        return -1;
    }
    if (!strcmp(mode,"exit-full")) {
        static int blocked;
        if (blocked) {errno=ENOSPC; return -1;}
        if (n==19 && !memcmp(buf,"code 23 group clean",19)) {
            blocked=1;
            return REAL_WRITE(fd,buf,2);
        }
    } else if (!strcmp(mode,"full")) {
        static int transient;
        if (transient < 2) { errno = transient++ ? EINTR : EAGAIN; return -1; }
        off_t left = 4096 - lseek(fd,0,SEEK_CUR);
        if (left <= 0) { errno = ENOSPC; return -1; }
        if ((size_t)left < n) n = (size_t)left;
    } else if (!strcmp(mode,"torn") || (!strcmp(mode,"named") && n == 3 && !memcmp(buf,"\t!\n",3))) {
        ssize_t count = REAL_WRITE(fd,buf,!strcmp(mode,"torn") ? 1 : n);
        raise(SIGSTOP);
        return count;
    }
    return REAL_WRITE(fd,buf,n);
}

int fault_kill(pid_t pid, int sig) {
    const char *mode = getenv("HOLD_TEST_FAULT");
    static int raced;
    if (!raced && pid < 0 && sig == SIGTERM && mode && !strcmp(mode,"exit-race")) {
        raced = 1;
        if (REAL_KILL(-pid,SIGKILL)) abort();
        siginfo_t status;
        if (waitid(P_PID,(id_t)-pid,&status,WEXITED|WNOWAIT)) abort();
    }
    if (pid < 0 && mode && (!strcmp(mode,"deny-term") || !strcmp(mode,"deny-kill"))
        && sig == (!strcmp(mode,"deny-term") ? SIGTERM : SIGKILL)) {
        errno = EPERM;
        return -1;
    }
    return REAL_KILL(pid,sig);
}
