// Historical LS9 ownership experiment. Restarting the shared handler caused
// reboots on p3957. Only the disposable SELFTEST fixture may exercise restart.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SELFTEST
#define BIN_DIR "/system/bin"
#define PCM "/proc/asound/card0/pcm0p/sub0/status"
#define ADDRESS "/sys/class/bluetooth/hci0/address"
#define PROPERTIES "/dev/__properties__"
#else
#define BIN_DIR "/tmp/fixture"
#define PCM BIN_DIR "/pcm"
#define ADDRESS BIN_DIR "/identity"
#define PROPERTIES BIN_DIR "/properties"
#endif
#define SERVICE BIN_DIR "/MessageBoxHandler"

static int read_text(const char *path, char *buf, size_t size) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    ssize_t n = read(fd, buf, size - 1);
    close(fd);
    if (n <= 0 || (size_t)n == size - 1) return -1;
    buf[n] = 0;
    return (int)n;
}

// Check the executable again before signalling. Never launch a duplicate.
static int owner(void) {
    DIR *dir = opendir("/proc");
    if (!dir) return -1;
    int pid = 0;
    struct dirent *entry;
    while ((entry = readdir(dir))) {
        int id = atoi(entry->d_name);
        if (id <= 1) continue;
        char path[64], target[256];
        snprintf(path, sizeof(path), "/proc/%d/exe", id);
        ssize_t n = readlink(path, target, sizeof(target));
        if (n == sizeof(SERVICE) - 1 && !memcmp(target, SERVICE, n)) {
            if (pid) {
                pid = -1;
                break;
            }
            pid = id;
        }
    }
    closedir(dir);
    return pid;
}

static char environment[8192], *env[96], identity[64];
static int properties = -1, workspace = -1;

static int prepare(int pid) {
    if (owner() != pid || chdir(BIN_DIR) || access(SERVICE, X_OK)) return -1;
    char path[80], target[128];
    snprintf(path, sizeof(path), "/proc/%d/environ", pid);
    int len = read_text(path, environment, sizeof(environment));
    if (len <= 0 || environment[len - 1]) return -1;
    size_t i = 0;
    for (char *s = environment; s < environment + len; s += strlen(s) + 1) {
        if (i >= sizeof(env) / sizeof(*env) - 1) return -1;
        env[i++] = s;
        if (!strncmp(s, "ANDROID_PROPERTY_WORKSPACE=", 27)) workspace = atoi(s + 27);
    }
    if (workspace < 3 || workspace > 1023) return -1;
    snprintf(path, sizeof(path), "/proc/%d/fd/%d", pid, workspace);
    ssize_t n = readlink(path, target, sizeof(target));
    if (n < (ssize_t)strlen(PROPERTIES) || memcmp(target, PROPERTIES, strlen(PROPERTIES)))
        return -1;
    properties = open(path, O_RDONLY | O_CLOEXEC);
    if (properties < 0 || read_text(ADDRESS, identity, sizeof(identity)) < 17) return -1;
    return 0;
}

static int idle(void) {
    char text[512];
    return read_text(PCM, text, sizeof(text)) > 0 && !strcmp(text, "closed\n");
}

// Linux HCIGETDEVLIST, including controllers hidden from management.
static int flags(void) {
#ifdef SELFTEST
    return owner() > 0 ? 5 : 0;
#else
    struct {
        uint16_t count;
        struct {
            uint16_t id;
            uint32_t flags;
        } list[4];
    } devices = {.count = 4};
    int fd = socket(AF_BLUETOOTH, SOCK_RAW | SOCK_CLOEXEC, 1);
    if (fd < 0) return -1;
    int result = ioctl(fd, _IOR('H', 210, int), &devices);
    close(fd);
    if (result || devices.count != 1 || devices.list[0].id != 0) return -1;
    return (int)devices.list[0].flags;
#endif
}

static int same_adapter(void) {
    char current[64];
    return read_text(ADDRESS, current, sizeof(current)) > 0 && !strcmp(identity, current);
}

static int trial(int pid) {
    if (!idle() || owner() != pid || !same_adapter() || kill(pid, SIGTERM)) return 10;
    puts("stock stop requested");
    for (int i = 0; i < 40; ++i) {
        usleep(100000);
        if (owner() != 0 || flags() != 0) continue;
        if (!same_adapter() || !idle()) return 11;
#ifdef RESTART_ONLY
        // Match the ownership trial's dwell time, leaving the adapter alone.
        puts("restart only: no HCI bind");
        usleep(200000);
        return 0;
#elif defined(SELFTEST)
        if (getenv("TEST_CRASH")) raise(SIGKILL);
        if (getenv("TEST_STALL"))
            for (;;)
                pause();
        return getenv("TEST_BUSY") ? 13 : 0;
#else
        int fd = socket(AF_BLUETOOTH, SOCK_RAW | SOCK_CLOEXEC, 1);
        if (fd < 0) return 12;
        const struct {
            uint16_t family, index, channel;
        } user = {AF_BLUETOOTH, 0, 1};
        if (bind(fd, (const struct sockaddr *)&user, sizeof(user))) {
            perror("user bind");
            close(fd);
            return 13;
        }
        puts("exclusive hci0 bind OK");
        usleep(200000);
        int during = flags();
        int rc = close(fd);
        printf("flags during=%x close=%d\n", during, rc);
        return rc == 0 ? 0 : 14;
#endif
    }
    return 15;
}

// A separate parent keeps the launch environment and property workspace
// open even if the worker crashes or times out with the radio claimed.
static int supervise(int (*worker)(int), int pid, int ticks) {
    pid_t child = fork();
    if (child < 0) return 20;
    if (!child) _exit(worker(pid));
    int status;
    for (int i = 0; i < ticks; ++i) {
        pid_t result = waitpid(child, &status, WNOHANG);
        if (result == child) return WIFEXITED(status) ? WEXITSTATUS(status) : 21;
        if (result < 0 && errno != EINTR) return 22;
        usleep(100000);
    }
    kill(child, SIGKILL); // Only our own unreaped worker.
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {
    }
    return 23;
}

static int launch(void) {
    pid_t child = fork();
    if (child) return child;
    if (setsid() < 0 || dup2(properties, workspace) < 0 || fcntl(workspace, F_SETFD, 0) < 0)
        _exit(125);
    int null = open("/dev/null", O_RDWR);
    if (null < 0) _exit(125);
    for (int i = 0; i < 3; ++i)
        if (dup2(null, i) < 0) _exit(125);
    for (int i = 3; i < 1024; ++i)
        if (i != workspace) close(i);
    signal(SIGPIPE, SIG_DFL);
    signal(SIGHUP, SIG_DFL);
    signal(SIGTERM, SIG_DFL);
    signal(SIGINT, SIG_IGN);
    signal(SIGQUIT, SIG_IGN);
    char *args[] = {"./MessageBoxHandler", NULL};
    execve(SERVICE, args, env);
    _exit(126);
}

static int restore(int original) {
    int attempts = 0, stable = 0, previous = 0;
    for (int i = 0; i < 180; ++i) {
        usleep(100000);
        int pid = owner();
        if (pid == 0 && attempts < 2) {
            ++attempts;
            printf("stock restart %d pid=%d\n", attempts, launch());
            usleep(500000);
        }
        int f = flags();
        if (pid > 1 && pid == previous && f >= 0 && (f & 5) == 5 && same_adapter()) {
            if (++stable >= 20) {
                printf("stock %s pid=%d flags=%x identity unchanged\n",
                       pid == original ? "retained" : "restored", pid, f);
                return 0;
            }
        } else
            stable = 0;
        previous = pid;
    }
    fputs("stock recovery not confirmed\n", stderr);
    return 30;
}

int main(int argc, char **argv) {
    // Independent of the selected source, handler and pairing database.
    // Query only the kernel list. Never bind a controller or send commands.
    if (argc == 2 && !strcmp(argv[1], "--flags")) {
        int f = flags();
        if (f < 0) {
            fputs("Cannot verify a single controller at hci0.\n", stderr);
            return 2;
        }
        printf("hci0 flags=0x%x up=%d running=%d\n", (unsigned)f, !!(f & 1), !!(f & 4));
        return 0;
    }
#ifdef RESTART_ONLY
    const char *action = "--restart-only";
#else
    const char *action = "--trial";
#endif
    if (argc != 3 || (strcmp(argv[1], "--check") && strcmp(argv[1], action))) return 1;
#ifndef SELFTEST
    if (!strcmp(argv[1], action)) {
        fputs("Refusing shared handler restart: p3957 lost controls and rebooted.\n", stderr);
        return 1;
    }
#endif
    int pid = atoi(argv[2]);
    int lock = open(SERVICE, O_RDONLY | O_CLOEXEC);
    if (pid <= 1 || lock < 0 || flock(lock, LOCK_EX | LOCK_NB) || prepare(pid)) return 2;
    int f = flags();
    printf("stock pid=%d flags=%x idle=%d workspace=%d\n", pid, f, idle(), workspace);
    if (!idle() || f < 0 || (f & 5) != 5 || !same_adapter()) return 3;
    if (!strcmp(argv[1], "--check")) return 0;
    setbuf(stdout, NULL);
    signal(SIGPIPE, SIG_IGN);
    signal(SIGHUP, SIG_IGN);
    signal(SIGTERM, SIG_IGN);
    signal(SIGINT, SIG_IGN);
    signal(SIGCHLD, SIG_DFL);
    int result = supervise(trial, pid, 70);
    printf("worker=%d flags after=%x\n", result, flags());
    int recovery = restore(pid);
    return recovery ? recovery : result;
}
