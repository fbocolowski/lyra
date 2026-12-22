/*
 * Runs a call into Apple's Android libraries so that an abort inside it returns here.
 *
 * Apple's code reports some failures (an invalid key response, a failed sign-in step) by
 * throwing a C++ exception through Android's libc++. Nothing on our side can catch it, so
 * it ends in abort(). A SIGABRT handler jumps back to the innermost guard on the thread
 * that aborted; an abort outside any guard still ends the process.
 *
 * Rust cannot call sigsetjmp itself, so this file holds the only C in the crate.
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <string.h>

static __thread sigjmp_buf *volatile innermost;
#if defined(__aarch64__)
/*
 * Android Bionic stores its stack canary at TPIDR_EL0+0x28 (bytes 40..47), whereas glibc
 * places executable Variant-I TLS variables at TPIDR_EL0 + max(16, p_align). Keeping a
 * 64-byte-aligned thread-local padding symbol forces PT_TLS p_align >= 64 so executable TLS
 * starts at TPIDR_EL0+0x40+ and cannot collide with Apple's stack canary slot.
 */
_Alignas(64) __thread unsigned char lyra_aarch64_tls_canary_pad[64]
    __attribute__((used, aligned(64)));
#endif
/* The SIGABRT disposition before ours, for aborts outside any guard. */
static struct sigaction previous;
static pthread_once_t installed = PTHREAD_ONCE_INIT;

static void on_abort(int sig)
{
    sigjmp_buf *target = innermost;
    if (target) {
        innermost = NULL;
        siglongjmp(*target, 1);
    }
    sigaction(sig, &previous, NULL);
    raise(sig);
}

/* One process-wide handler: guards on other threads may be running at any moment, so it is
 * never swapped per call. */
static void install(void)
{
#if defined(__aarch64__)
    /* Retain the 64-byte-aligned TLS symbol across linker --gc-sections. */
    __asm__ volatile("" : : "r"(lyra_aarch64_tls_canary_pad));
#endif
    struct sigaction ours;
    memset(&ours, 0, sizeof ours);
    ours.sa_handler = on_abort;
    sigemptyset(&ours.sa_mask);
    ours.sa_flags = SA_NODEFER;
    sigaction(SIGABRT, &ours, &previous);
}

/* Calls body(ctx). Returns 0 when it returned, 1 when it aborted. */
int lyra_guarded_call(void (*body)(void *), void *ctx)
{
    if (!body) {
        return 1;
    }
    pthread_once(&installed, install);
    sigjmp_buf here;
    sigjmp_buf *volatile outer = innermost;
    volatile int aborted = 0;
    if (sigsetjmp(here, 1) == 0) {
        innermost = &here;
        body(ctx);
    } else {
        aborted = 1;
    }
    innermost = outer;
    return aborted;
}
