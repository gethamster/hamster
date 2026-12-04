/*
 * /usr/local/bin/system-agent in the delivery thread images (sandbox contract 1).
 *
 * The images do not carry the agent: the lifecycle owner delivers the installed
 * release's agent into /sandbox/.system-agent at every start. This launcher runs it as
 * a child instead of replacing itself, so the sandbox policies' binary rules, which
 * match a process's executable or any of its ancestors, keep naming this one stable
 * path. It forwards termination signals and exits as the agent did.
 */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static const char AGENT[] = "/sandbox/.system-agent/bin/system-agent";
static volatile pid_t child;

static void forward(int signal_number) {
    if (child > 0) {
        kill(child, signal_number);
    }
}

int main(int argc, char **argv) {
    static const int forwarded[] = {SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2, SIGWINCH, SIGCONT};
    sigset_t all, previous;
    (void)argc;
    sigfillset(&all);
    sigprocmask(SIG_BLOCK, &all, &previous);
    child = fork();
    if (child < 0) {
        perror("system-agent: fork");
        return 127;
    }
    if (child == 0) {
        sigprocmask(SIG_SETMASK, &previous, NULL);
        execv(AGENT, argv);
        fprintf(stderr, "system-agent: cannot run %s: %s (the lifecycle owner delivers it at sandbox start)\n",
                AGENT, strerror(errno));
        _exit(127);
    }
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = forward;
    sigemptyset(&action.sa_mask);
    for (size_t index = 0; index < sizeof forwarded / sizeof forwarded[0]; index++) {
        sigaction(forwarded[index], &action, NULL);
    }
    sigprocmask(SIG_SETMASK, &previous, NULL);
    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR) {
            perror("system-agent: wait");
            return 127;
        }
    }
    if (WIFEXITED(status)) {
        return WEXITSTATUS(status);
    }
    if (WIFSIGNALED(status)) {
        int signal_number = WTERMSIG(status);
        signal(signal_number, SIG_DFL);
        sigprocmask(SIG_SETMASK, &previous, NULL);
        raise(signal_number);
        return 128 + signal_number;
    }
    return 1;
}
