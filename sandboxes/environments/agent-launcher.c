/*
 * /usr/local/bin/system-agent in the delivery thread images (sandbox contract 1).
 *
 * The images do not carry the agent: the lifecycle owner delivers the installed
 * release's agent into /var/lib/system-agent/current at every start, along with
 * its verified SHA-256 digest in .system-agent.sha256. This launcher:
 *   1. Opens the bundle directory, digest file, and target binary with O_NOFOLLOW
 *      and O_CLOEXEC, verifying ownership and read-only permissions via fstat().
 *   2. Streams the open binary file descriptor through SHA-256 and checks it in
 *      constant time against .system-agent.sha256 before executing anything.
 *   3. Confines the child process with a write-restricting Linux Landlock ruleset
 *      so neither the agent nor any untrusted workload it spawns can modify,
 *      unlink, or rename anything in /var/lib/system-agent.
 *   4. Executes the already-verified file descriptor via fexecve() to eliminate
 *      TOCTOU races, while keeping this launcher as the parent so OpenShell's
 *      ancestor-executable policies keep naming /usr/local/bin/system-agent.
 * It forwards termination signals and exits as the agent did.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#ifdef __linux__
#include <sys/prctl.h>
#include <sys/syscall.h>
#endif

extern char **environ;

#ifndef SYSTEM_AGENT_BUNDLE_DIR
#define SYSTEM_AGENT_BUNDLE_DIR "/var/lib/system-agent/current"
#endif

#ifndef SYSTEM_AGENT_LEGACY_BIN
#define SYSTEM_AGENT_LEGACY_BIN "/sandbox/.system-agent/bin/system-agent"
#endif

#define DIGEST_FILENAME ".system-agent.sha256"
#define BIN_SUBDIR "bin"
#define AGENT_FILENAME "system-agent"

static volatile pid_t child;

static void forward(int signal_number) {
    if (child > 0) {
        kill(child, signal_number);
    }
}

/* --- FIPS 180-4 SHA-256 (zero external dependencies for -static builds) --- */

typedef struct {
    uint32_t state[8];
    uint64_t bitlen;
    uint8_t data[64];
    size_t datalen;
} sha256_ctx;

static const uint32_t SHA256_K[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u,
    0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
    0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u,
    0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
    0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu,
    0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u,
    0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
    0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u,
    0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
    0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u,
    0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u,
    0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u,
    0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u
};

static inline uint32_t rotr32(uint32_t x, unsigned int n) {
    return (x >> n) | (x << (32u - n));
}

static void sha256_transform(sha256_ctx *ctx, const uint8_t block[64]) {
    uint32_t w[64];
    for (int i = 0; i < 16; i++) {
        w[i] = ((uint32_t)block[i * 4] << 24) |
               ((uint32_t)block[i * 4 + 1] << 16) |
               ((uint32_t)block[i * 4 + 2] << 8) |
               ((uint32_t)block[i * 4 + 3]);
    }
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = rotr32(w[i - 15], 7) ^ rotr32(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = rotr32(w[i - 2], 17) ^ rotr32(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }

    uint32_t a = ctx->state[0];
    uint32_t b = ctx->state[1];
    uint32_t c = ctx->state[2];
    uint32_t d = ctx->state[3];
    uint32_t e = ctx->state[4];
    uint32_t f = ctx->state[5];
    uint32_t g = ctx->state[6];
    uint32_t h = ctx->state[7];

    for (int i = 0; i < 64; i++) {
        uint32_t s1 = rotr32(e, 6) ^ rotr32(e, 11) ^ rotr32(e, 25);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t temp1 = h + s1 + ch + SHA256_K[i] + w[i];
        uint32_t s0 = rotr32(a, 2) ^ rotr32(a, 13) ^ rotr32(a, 22);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        uint32_t temp2 = s0 + maj;

        h = g;
        g = f;
        f = e;
        e = d + temp1;
        d = c;
        c = b;
        b = a;
        a = temp1 + temp2;
    }

    ctx->state[0] += a;
    ctx->state[1] += b;
    ctx->state[2] += c;
    ctx->state[3] += d;
    ctx->state[4] += e;
    ctx->state[5] += f;
    ctx->state[6] += g;
    ctx->state[7] += h;
}

static void sha256_init(sha256_ctx *ctx) {
    ctx->datalen = 0;
    ctx->bitlen = 0;
    ctx->state[0] = 0x6a09e667u;
    ctx->state[1] = 0xbb67ae85u;
    ctx->state[2] = 0x3c6ef372u;
    ctx->state[3] = 0xa54ff53au;
    ctx->state[4] = 0x510e527fu;
    ctx->state[5] = 0x9b05688cu;
    ctx->state[6] = 0x1f83d9abu;
    ctx->state[7] = 0x5be0cd19u;
}

static void sha256_update(sha256_ctx *ctx, const uint8_t *data, size_t len) {
    for (size_t i = 0; i < len; i++) {
        ctx->data[ctx->datalen++] = data[i];
        if (ctx->datalen == 64) {
            sha256_transform(ctx, ctx->data);
            ctx->bitlen += 512;
            ctx->datalen = 0;
        }
    }
}

static void sha256_final(sha256_ctx *ctx, uint8_t hash[32]) {
    size_t i = ctx->datalen;
    ctx->bitlen += (uint64_t)ctx->datalen * 8u;

    ctx->data[i++] = 0x80u;
    if (i > 56) {
        while (i < 64) {
            ctx->data[i++] = 0x00u;
        }
        sha256_transform(ctx, ctx->data);
        i = 0;
    }
    while (i < 56) {
        ctx->data[i++] = 0x00u;
    }
    for (int shift = 56; shift >= 0; shift -= 8) {
        ctx->data[i++] = (uint8_t)((ctx->bitlen >> shift) & 0xffu);
    }
    sha256_transform(ctx, ctx->data);

    for (int word = 0; word < 8; word++) {
        hash[word * 4]     = (uint8_t)((ctx->state[word] >> 24) & 0xffu);
        hash[word * 4 + 1] = (uint8_t)((ctx->state[word] >> 16) & 0xffu);
        hash[word * 4 + 2] = (uint8_t)((ctx->state[word] >> 8) & 0xffu);
        hash[word * 4 + 3] = (uint8_t)(ctx->state[word] & 0xffu);
    }
}

static int hex_nibble(char ch) {
    if (ch >= '0' && ch <= '9') return ch - '0';
    if (ch >= 'a' && ch <= 'f') return 10 + (ch - 'a');
    return -1;
}

static int parse_hex64(const char *buf, size_t len, uint8_t out[32]) {
    while (len > 0 && (buf[len - 1] == '\n' || buf[len - 1] == '\r')) {
        len--;
    }
    if (len != 64) {
        return -1;
    }
    for (size_t i = 0; i < 32; i++) {
        int hi = hex_nibble(buf[i * 2]);
        int lo = hex_nibble(buf[i * 2 + 1]);
        if (hi < 0 || lo < 0) {
            return -1;
        }
        out[i] = (uint8_t)((hi << 4) | lo);
    }
    return 0;
}

static int constant_time_eq32(const uint8_t a[32], const uint8_t b[32]) {
    volatile uint8_t diff = 0;
    for (size_t i = 0; i < 32; i++) {
        diff |= (uint8_t)(a[i] ^ b[i]);
    }
    return diff == 0;
}

static int trusted_owner(uid_t owner, uid_t effective_uid) {
    return owner == 0 || owner == effective_uid;
}

static ssize_t read_all_small(int fd, char *buf, size_t cap) {
    size_t total = 0;
    while (total < cap) {
        ssize_t n = read(fd, buf + total, cap - total);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) break;
        total += (size_t)n;
    }
    return (ssize_t)total;
}

/*
 * Opens the legacy /sandbox/.system-agent/bin/system-agent when an older
 * lifecycle owner or older Landlock policy delivered the bundle there and
 * /var/lib/system-agent/current does not exist (ENOENT). Never called when
 * /var/lib/system-agent/current exists.
 */
static int open_legacy_agent(int *is_shebang) {
    uid_t euid = geteuid();
    struct stat st;
    int agent_fd = open(SYSTEM_AGENT_LEGACY_BIN, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (agent_fd < 0) {
        fprintf(stderr, "system-agent: cannot open %s or legacy %s: %s (the lifecycle owner delivers it at sandbox start)\n",
                SYSTEM_AGENT_BUNDLE_DIR, SYSTEM_AGENT_LEGACY_BIN, strerror(errno));
        return -1;
    }
    if (fstat(agent_fd, &st) < 0) {
        fprintf(stderr, "system-agent: fstat failed on %s: %s\n",
                SYSTEM_AGENT_LEGACY_BIN, strerror(errno));
        close(agent_fd);
        return -1;
    }
    if (!S_ISREG(st.st_mode) || !trusted_owner(st.st_uid, euid) ||
        (st.st_mode & (S_ISUID | S_ISGID)) != 0 || (st.st_mode & 0111) == 0 ||
        st.st_size <= 0) {
        fprintf(stderr, "system-agent: refused untrusted legacy executable %s (uid=%u mode=%04o)\n",
                SYSTEM_AGENT_LEGACY_BIN, (unsigned)st.st_uid, (unsigned)(st.st_mode & 07777));
        close(agent_fd);
        return -1;
    }
    uint8_t head[2] = {0, 0};
    ssize_t n = read(agent_fd, head, sizeof head);
    if (n < 0 || lseek(agent_fd, 0, SEEK_SET) < 0) {
        fprintf(stderr, "system-agent: failed reading %s: %s\n",
                SYSTEM_AGENT_LEGACY_BIN, strerror(errno));
        close(agent_fd);
        return -1;
    }
    if (n == 2 && head[0] == '#' && head[1] == '!') {
        *is_shebang = 1;
    }
    return agent_fd;
}

/*
 * Opens SYSTEM_AGENT_BUNDLE_DIR/bin/system-agent without following symlinks,
 * validates ownership/read-only permissions and its SHA-256 digest against
 * SYSTEM_AGENT_BUNDLE_DIR/.system-agent.sha256, and returns the open fd
 * positioned at offset 0. Sets *is_shebang = 1 when the file starts with "#!".
 * Falls back to SYSTEM_AGENT_LEGACY_BIN strictly when SYSTEM_AGENT_BUNDLE_DIR
 * does not exist (ENOENT) for rolling upgrades with older lifecycle owners.
 */
static int open_and_verify_agent(int *is_shebang, int *used_legacy) {
    uid_t euid = geteuid();
    int dir_fd = -1, digest_fd = -1, bin_dir_fd = -1, agent_fd = -1;
    struct stat st;

    *is_shebang = 0;
    *used_legacy = 0;

    dir_fd = open(SYSTEM_AGENT_BUNDLE_DIR, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (dir_fd < 0) {
        if (errno == ENOENT) {
            *used_legacy = 1;
            return open_legacy_agent(is_shebang);
        }
        fprintf(stderr, "system-agent: cannot open bundle %s: %s (the lifecycle owner delivers it at sandbox start)\n",
                SYSTEM_AGENT_BUNDLE_DIR, strerror(errno));
        goto fail;
    }
    if (fstat(dir_fd, &st) < 0) {
        fprintf(stderr, "system-agent: fstat failed on %s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, strerror(errno));
        goto fail;
    }
    if (!S_ISDIR(st.st_mode) || !trusted_owner(st.st_uid, euid) || (st.st_mode & 0222) != 0) {
        fprintf(stderr, "system-agent: refused untrusted bundle directory %s (uid=%u mode=%04o)\n",
                SYSTEM_AGENT_BUNDLE_DIR, (unsigned)st.st_uid, (unsigned)(st.st_mode & 07777));
        goto fail;
    }

    digest_fd = openat(dir_fd, DIGEST_FILENAME, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (digest_fd < 0) {
        fprintf(stderr, "system-agent: missing digest file %s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, DIGEST_FILENAME, strerror(errno));
        goto fail;
    }
    if (fstat(digest_fd, &st) < 0) {
        fprintf(stderr, "system-agent: fstat failed on %s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, DIGEST_FILENAME, strerror(errno));
        goto fail;
    }
    if (!S_ISREG(st.st_mode) || !trusted_owner(st.st_uid, euid) || (st.st_mode & 0222) != 0 ||
        st.st_size < 64 || st.st_size > 66) {
        fprintf(stderr, "system-agent: refused untrusted digest file %s/%s (uid=%u mode=%04o size=%lld)\n",
                SYSTEM_AGENT_BUNDLE_DIR, DIGEST_FILENAME, (unsigned)st.st_uid,
                (unsigned)(st.st_mode & 07777), (long long)st.st_size);
        goto fail;
    }
    char digest_buf[72];
    ssize_t digest_len = read_all_small(digest_fd, digest_buf, sizeof digest_buf);
    close(digest_fd);
    digest_fd = -1;
    uint8_t expected[32];
    if (digest_len < 64 || digest_len > 66 || parse_hex64(digest_buf, (size_t)digest_len, expected) != 0) {
        fprintf(stderr, "system-agent: malformed digest in %s/%s\n",
                SYSTEM_AGENT_BUNDLE_DIR, DIGEST_FILENAME);
        goto fail;
    }

    bin_dir_fd = openat(dir_fd, BIN_SUBDIR, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (bin_dir_fd < 0) {
        fprintf(stderr, "system-agent: cannot open %s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, strerror(errno));
        goto fail;
    }
    if (fstat(bin_dir_fd, &st) < 0) {
        fprintf(stderr, "system-agent: fstat failed on %s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, strerror(errno));
        goto fail;
    }
    if (!S_ISDIR(st.st_mode) || !trusted_owner(st.st_uid, euid) || (st.st_mode & 0222) != 0) {
        fprintf(stderr, "system-agent: refused untrusted binary directory %s/%s (uid=%u mode=%04o)\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, (unsigned)st.st_uid, (unsigned)(st.st_mode & 07777));
        goto fail;
    }

    agent_fd = openat(bin_dir_fd, AGENT_FILENAME, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (agent_fd < 0) {
        fprintf(stderr, "system-agent: cannot open %s/%s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, AGENT_FILENAME, strerror(errno));
        goto fail;
    }
    if (fstat(agent_fd, &st) < 0) {
        fprintf(stderr, "system-agent: fstat failed on %s/%s/%s: %s\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, AGENT_FILENAME, strerror(errno));
        goto fail;
    }
    if (!S_ISREG(st.st_mode) || !trusted_owner(st.st_uid, euid) || (st.st_mode & 0222) != 0 ||
        (st.st_mode & (S_ISUID | S_ISGID)) != 0 || (st.st_mode & 0111) == 0 ||
        st.st_size <= 0) {
        fprintf(stderr, "system-agent: refused untrusted executable %s/%s/%s (uid=%u mode=%04o)\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, AGENT_FILENAME,
                (unsigned)st.st_uid, (unsigned)(st.st_mode & 07777));
        goto fail;
    }

    close(bin_dir_fd);
    bin_dir_fd = -1;
    close(dir_fd);
    dir_fd = -1;

    sha256_ctx ctx;
    sha256_init(&ctx);
    uint8_t buf[65536];
    uint8_t head[2] = {0, 0};
    size_t head_len = 0;
    for (;;) {
        ssize_t n = read(agent_fd, buf, sizeof buf);
        if (n < 0) {
            if (errno == EINTR) continue;
            fprintf(stderr, "system-agent: failed reading %s/%s/%s: %s\n",
                    SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, AGENT_FILENAME, strerror(errno));
            goto fail;
        }
        if (n == 0) break;
        for (size_t i = 0; i < (size_t)n && head_len < 2; i++) {
            head[head_len++] = buf[i];
        }
        sha256_update(&ctx, buf, (size_t)n);
    }
    uint8_t computed[32];
    sha256_final(&ctx, computed);
    if (!constant_time_eq32(computed, expected)) {
        fprintf(stderr, "system-agent: refused %s/%s/%s: SHA-256 digest mismatch\n",
                SYSTEM_AGENT_BUNDLE_DIR, BIN_SUBDIR, AGENT_FILENAME);
        goto fail;
    }
    if (lseek(agent_fd, 0, SEEK_SET) < 0) {
        fprintf(stderr, "system-agent: failed rewinding executable fd: %s\n", strerror(errno));
        goto fail;
    }
    if (head_len == 2 && head[0] == '#' && head[1] == '!') {
        *is_shebang = 1;
    }
    return agent_fd;

fail:
    if (agent_fd >= 0) close(agent_fd);
    if (bin_dir_fd >= 0) close(bin_dir_fd);
    if (digest_fd >= 0) close(digest_fd);
    if (dir_fd >= 0) close(dir_fd);
    return -1;
}

#ifdef __linux__
/* --- Linux Landlock write-confinement for the launched agent & its descendants --- */

#ifndef SYS_landlock_create_ruleset
#define SYS_landlock_create_ruleset 444
#endif
#ifndef SYS_landlock_add_rule
#define SYS_landlock_add_rule 445
#endif
#ifndef SYS_landlock_restrict_self
#define SYS_landlock_restrict_self 446
#endif

#define LL_CREATE_RULESET_VERSION (1u << 0)
#define LL_RULE_PATH_BENEATH 1u

#define LL_FS_WRITE_FILE  (1ULL << 1)
#define LL_FS_REMOVE_DIR  (1ULL << 4)
#define LL_FS_REMOVE_FILE (1ULL << 5)
#define LL_FS_MAKE_CHAR   (1ULL << 6)
#define LL_FS_MAKE_DIR    (1ULL << 7)
#define LL_FS_MAKE_REG    (1ULL << 8)
#define LL_FS_MAKE_SOCK   (1ULL << 9)
#define LL_FS_MAKE_FIFO   (1ULL << 10)
#define LL_FS_MAKE_BLOCK  (1ULL << 11)
#define LL_FS_MAKE_SYM    (1ULL << 12)
#define LL_FS_REFER       (1ULL << 13)
#define LL_FS_TRUNCATE    (1ULL << 14)

struct ll_ruleset_attr {
    uint64_t handled_access_fs;
};

struct ll_path_beneath_attr {
    uint64_t allowed_access;
    int32_t parent_fd;
} __attribute__((packed));

/*
 * Applies an irreversible Landlock ruleset that restricts only filesystem
 * mutation rights (write/remove/make/refer/truncate), permitting mutations
 * solely under workload-writable paths and excluding /var/lib/system-agent.
 * Read and execute permissions remain governed by any outer Landlock policy.
 */
static int apply_bundle_write_lockdown(void) {
    long abi = syscall(SYS_landlock_create_ruleset, NULL, (size_t)0, LL_CREATE_RULESET_VERSION);
    if (abi < 0) {
        if (errno == ENOSYS || errno == EOPNOTSUPP) {
            return 0;
        }
        perror("system-agent: landlock version");
        return -1;
    }
    if (abi < 1) {
        return 0;
    }

    uint64_t dir_write = LL_FS_WRITE_FILE | LL_FS_REMOVE_DIR | LL_FS_REMOVE_FILE |
                         LL_FS_MAKE_CHAR | LL_FS_MAKE_DIR | LL_FS_MAKE_REG |
                         LL_FS_MAKE_SOCK | LL_FS_MAKE_FIFO | LL_FS_MAKE_BLOCK |
                         LL_FS_MAKE_SYM;
    uint64_t file_write = LL_FS_WRITE_FILE;
    if (abi >= 2) {
        dir_write |= LL_FS_REFER;
    }
    if (abi >= 3) {
        dir_write |= LL_FS_TRUNCATE;
        file_write |= LL_FS_TRUNCATE;
    }

    struct ll_ruleset_attr attr;
    attr.handled_access_fs = dir_write;
    int ruleset_fd = (int)syscall(SYS_landlock_create_ruleset, &attr, sizeof attr, 0u);
    if (ruleset_fd < 0) {
        perror("system-agent: landlock_create_ruleset");
        return -1;
    }

    static const char *const writable_paths[] = {
        "/sandbox",
        "/tmp",
        "/dev/null",
        "/dev",
        "/run",
        "/var/tmp",
    };
    for (size_t i = 0; i < sizeof writable_paths / sizeof writable_paths[0]; i++) {
        int path_fd = open(writable_paths[i], O_PATH | O_CLOEXEC);
        if (path_fd < 0) {
            continue;
        }
        struct stat st;
        if (fstat(path_fd, &st) == 0) {
            struct ll_path_beneath_attr rule;
            rule.parent_fd = path_fd;
            rule.allowed_access = S_ISDIR(st.st_mode) ? dir_write : file_write;
            if (syscall(SYS_landlock_add_rule, ruleset_fd, LL_RULE_PATH_BENEATH, &rule, 0u) < 0) {
                int saved = errno;
                close(path_fd);
                close(ruleset_fd);
                errno = saved;
                perror("system-agent: landlock_add_rule");
                return -1;
            }
        }
        close(path_fd);
    }

    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0) {
        int saved = errno;
        close(ruleset_fd);
        errno = saved;
        perror("system-agent: prctl(PR_SET_NO_NEW_PRIVS)");
        return -1;
    }
    if (syscall(SYS_landlock_restrict_self, ruleset_fd, 0u) < 0) {
        int saved = errno;
        close(ruleset_fd);
        errno = saved;
        perror("system-agent: landlock_restrict_self");
        return -1;
    }
    close(ruleset_fd);
    return 0;
}
#endif

int main(int argc, char **argv) {
    static const int forwarded[] = {SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2, SIGWINCH, SIGCONT};
    sigset_t all, previous;
    (void)argc;

    int is_shebang = 0;
    int used_legacy = 0;
    int agent_fd = open_and_verify_agent(&is_shebang, &used_legacy);
    if (agent_fd < 0) {
        return 126;
    }

    sigfillset(&all);
    sigprocmask(SIG_BLOCK, &all, &previous);
    child = fork();
    if (child < 0) {
        close(agent_fd);
        perror("system-agent: fork");
        return 127;
    }
    if (child == 0) {
        sigprocmask(SIG_SETMASK, &previous, NULL);
#ifdef __linux__
#ifndef SYSTEM_AGENT_SKIP_LANDLOCK
        if (apply_bundle_write_lockdown() < 0) {
            _exit(126);
        }
#endif
        if (is_shebang) {
            /* Linux fexecve() on a #! script requires fd to stay open for the interpreter. */
            if (fcntl(agent_fd, F_SETFD, 0) < 0) {
                perror("system-agent: fcntl");
                _exit(127);
            }
        }
        (void)used_legacy;
        fexecve(agent_fd, argv, environ);
        fprintf(stderr, "system-agent: fexecve failed for %s: %s\n",
                used_legacy ? SYSTEM_AGENT_LEGACY_BIN
                            : SYSTEM_AGENT_BUNDLE_DIR "/" BIN_SUBDIR "/" AGENT_FILENAME,
                strerror(errno));
        _exit(127);
#else
        (void)is_shebang;
        close(agent_fd);
        const char *target = used_legacy
            ? SYSTEM_AGENT_LEGACY_BIN
            : SYSTEM_AGENT_BUNDLE_DIR "/" BIN_SUBDIR "/" AGENT_FILENAME;
        execv(target, argv);
        fprintf(stderr, "system-agent: cannot run %s: %s\n", target, strerror(errno));
        _exit(127);
#endif
    }
    close(agent_fd);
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
