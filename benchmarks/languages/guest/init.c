// PID 1 of the guest. Static C, so that the measurement is not about itself. The kernel hands unknown command line
// words over as environment: MODE (none, beside, wait), AGENT and USERCMD (commas for blanks), and the agent's settings.
// It tells the host over vsock when things happen and runs commands the host sends.
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/vm_sockets.h>
#include <net/if.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int host = -1;
static double ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void tell(const char *what) { dprintf(host, "%s %.3f\n", what, ms()); }
static void put(const char *path, const char *text) { int f = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644); if (f >= 0) { (void)!write(f, text, strlen(text)); close(f); } }
static const char *env(const char *k, const char *d) { const char *v = getenv(k); return v && *v ? v : d; }

// Starts "prog,arg,arg" in a cgroup; its output comes back through a pipe.
static int start(const char *cmd, const char *cgroup, int uid, int idle) {
	int p[2]; if (pipe2(p, O_CLOEXEC)) return -1;
	pid_t pid = fork();
	if (!pid) {
		put(cgroup, "0"); dup2(p[1], 1); dup2(p[1], 2); setsid();
		if (idle) { struct sched_param sp = {0}; syscall(SYS_sched_setscheduler, 0, SCHED_IDLE, &sp); }
		if (uid && (setgid(uid) || setuid(uid))) _exit(126);
		char *copy = strdup(cmd), *argv[32]; int n = 0;
		for (char *w = strtok(copy, ","); w && n < 31; w = strtok(0, ",")) argv[n++] = w;
		argv[n] = 0; execv(argv[0], argv); _exit(127);
	}
	if (!uid) { char b[16]; snprintf(b, sizeof b, "%d", pid); put("/run/agent.pid", b); }
	close(p[1]); fcntl(p[0], F_SETFL, O_NONBLOCK); return p[0];
}

static int vsock(unsigned cid, unsigned port, int server) {
	int s = socket(AF_VSOCK, SOCK_STREAM | SOCK_CLOEXEC, 0); struct sockaddr_vm a = {.svm_family = AF_VSOCK, .svm_cid = cid, .svm_port = port};
	if (server ? bind(s, (void *)&a, sizeof a) || listen(s, 8) : connect(s, (void *)&a, sizeof a)) return -1;
	return s;
}

static void command(int c) { // one line in, the output of sh -c out
	if (fork()) { close(c); return; }
	char b[8192]; size_t n = 0;
	while (n < sizeof b - 1 && read(c, b + n, 1) == 1 && b[n] != '\n') n++;
	b[n] = 0; dup2(c, 1); dup2(c, 2); setsid(); execl("/bin/sh", "sh", "-c", b, (char *)0); _exit(127);
}

int main(int argc, char **argv) {
	if (argc == 3 && !strcmp(argv[1], "spin")) { // a fixed piece of work, in ms
		double t = ms(); volatile unsigned long long x = 1; for (long i = atol(argv[2]); i > 0; i--) x = x * 6364136223846793005ull + 1;
		printf("%.3f\n", ms() - t); return 0;
	}
	if (getpid() != 1) return 1;
	mount("proc", "/proc", "proc", 0, 0); mount("sys", "/sys", "sysfs", 0, 0); mount("dev", "/dev", "devtmpfs", 0, 0);
	mount("tmp", "/tmp", "tmpfs", 0, "mode=1777"); mount("run", "/run", "tmpfs", 0, "mode=755"); mount("lib", "/var/lib", "tmpfs", 0, "mode=755");
	mount("cg", "/sys/fs/cgroup", "cgroup2", 0, 0); put("/sys/fs/cgroup/cgroup.subtree_control", "+cpu +memory");
	mkdir("/sys/fs/cgroup/agent", 0755); mkdir("/sys/fs/cgroup/user", 0755);
	setenv("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin", 1); setenv("HOME", "/tmp", 1); sethostname("sandbox", 7); signal(SIGPIPE, SIG_IGN);
	int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0); struct ifreq r = {.ifr_name = "lo", .ifr_flags = IFF_UP}; ioctl(s, SIOCSIFFLAGS, &r); close(s);
	host = vsock(2, 5000, 0); tell("init");

	const char *mode = env("MODE", "none"), *agent = env("AGENT", ""), *user = env("USERCMD", "");
	int wait = !strcmp(mode, "wait"), beside = !strcmp(mode, "beside"), log = open("/run/agent.log", O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
	int a = -1, u = -1, accepted = 0, ready = 0, l;
	if (wait || beside) { tell("agent-start"); a = start(agent, "/sys/fs/cgroup/agent/cgroup.procs", 0, beside); }
	if (*user && !wait) { tell("user-start"); u = start(user, "/sys/fs/cgroup/user/cgroup.procs", 1000, 0); }
	l = vsock(VMADDR_CID_ANY, 1024, 1); tell("up");
	for (;;) {
		struct pollfd p[] = {{u, POLLIN, 0}, {a, POLLIN, 0}, {l, POLLIN, 0}}; char b[4097];
		poll(p, 3, 1000); while (waitpid(-1, 0, WNOHANG) > 0) {}
		if (p[0].revents) {
			ssize_t n = read(u, b, 4096); b[n > 0 ? n : 0] = 0;
			if (n <= 0) { close(u); u = -1; tell("user-end"); }
			if (strstr(b, "ready") && !ready) { ready = 1; tell("user-ready"); }
			if (strstr(b, "worked")) tell("user-worked");
		}
		if (p[1].revents) {
			ssize_t n = read(a, b, 4096); b[n > 0 ? n : 0] = 0;
			if (n <= 0) { close(a); a = -1; tell("agent-end"); } else (void)!write(log, b, n);
			if ((strstr(b, "batch accepted") || strstr(b, "batches accepted")) && !accepted) {
				accepted = 1; tell("agent-accepted");
				if (wait && *user) { tell("user-start"); u = start(user, "/sys/fs/cgroup/user/cgroup.procs", 1000, 0); }
			}
		}
		if (p[2].revents) command(accept4(l, 0, 0, SOCK_CLOEXEC));
	}
}
