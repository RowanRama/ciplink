#ifdef _WIN32
// SRW locks and condition variables need Windows Vista or later
#if !defined(_WIN32_WINNT) || _WIN32_WINNT < 0x0600
#undef _WIN32_WINNT
#define _WIN32_WINNT 0x0600
#endif
#endif

#include <stdlib.h>
#include <string.h>
#include "shim.h"
#include "_cgo_export.h"

#ifdef _WIN32
#include <windows.h>
typedef SRWLOCK cl_mutex;
typedef CONDITION_VARIABLE cl_cond;
#define cl_mutex_init(m) InitializeSRWLock(m)
#define cl_mutex_destroy(m) ((void)0)
#define cl_lock(m) AcquireSRWLockExclusive(m)
#define cl_unlock(m) ReleaseSRWLockExclusive(m)
#define cl_cond_init(c) InitializeConditionVariable(c)
#define cl_cond_destroy(c) ((void)0)
#define cl_wait(c, m) SleepConditionVariableSRW(c, m, INFINITE, 0)
#define cl_signal(c) WakeAllConditionVariable(c)
#else
#include <pthread.h>
typedef pthread_mutex_t cl_mutex;
typedef pthread_cond_t cl_cond;
#define cl_mutex_init(m) pthread_mutex_init(m, NULL)
#define cl_mutex_destroy(m) pthread_mutex_destroy(m)
#define cl_lock(m) pthread_mutex_lock(m)
#define cl_unlock(m) pthread_mutex_unlock(m)
#define cl_cond_init(c) pthread_cond_init(c, NULL)
#define cl_cond_destroy(c) pthread_cond_destroy(c)
#define cl_wait(c, m) pthread_cond_wait(c, m)
#define cl_signal(c) pthread_cond_broadcast(c)
#endif

typedef struct cl_item {
    char *text;
    struct cl_item *next;
} cl_item;

struct cl_queue {
    cl_mutex lock;
    cl_cond ready;
    cl_item *head, *tail;
    int closed;
};

cl_queue *cl_queue_new(void) {
    cl_queue *q = calloc(1, sizeof *q);
    if (q) {
        cl_mutex_init(&q->lock);
        cl_cond_init(&q->ready);
    }
    return q;
}

// The CiplinkConnectionCallback: copies the event and wakes the goroutine. Never calls Go.
static void cl_queue_push(void *user, const char *json) {
    cl_queue *q = user;
    cl_item *item = malloc(sizeof *item);
    if (!item) {
        return;
    }
    item->text = strdup(json);
    item->next = NULL;
    if (!item->text) {
        free(item);
        return;
    }
    cl_lock(&q->lock);
    if (q->tail) {
        q->tail->next = item;
    } else {
        q->head = item;
    }
    q->tail = item;
    cl_signal(&q->ready);
    cl_unlock(&q->lock);
}

enum CiplinkStatus cl_queue_attach(const CiplinkDriver *driver, cl_queue *q) {
    return ciplink_set_connection_callback(driver, cl_queue_push, q);
}

char *cl_queue_next(cl_queue *q) {
    char *text = NULL;
    cl_lock(&q->lock);
    while (!q->head && !q->closed) {
        cl_wait(&q->ready, &q->lock);
    }
    if (q->head) {
        cl_item *item = q->head;
        q->head = item->next;
        if (!q->head) {
            q->tail = NULL;
        }
        text = item->text;
        free(item);
    }
    cl_unlock(&q->lock);
    return text;
}

void cl_queue_close(cl_queue *q) {
    cl_lock(&q->lock);
    q->closed = 1;
    cl_signal(&q->ready);
    cl_unlock(&q->lock);
}

void cl_queue_free(cl_queue *q) {
    if (!q) {
        return;
    }
    while (q->head) {
        cl_item *item = q->head;
        q->head = item->next;
        free(item->text);
        free(item);
    }
    cl_cond_destroy(&q->ready);
    cl_mutex_destroy(&q->lock);
    free(q);
}

// The CiplinkLogCallback: the one callback that calls Go (goCiplinkLog, which copies the record into a channel).
static void cl_log(void *user, enum CiplinkLogLevel level, const char *target, const char *message) {
    goCiplinkLog((uintptr_t)user, (int)level, (char *)target, (char *)message);
}

enum CiplinkStatus cl_set_log(uintptr_t handle, int32_t level) {
    return ciplink_set_log_callback(handle ? cl_log : NULL, (void *)handle, level);
}

// The CiplinkNodeCallback of cl_scan_port: runs on the thread that called ciplink_scan_port, a Go thread.
static bool cl_scan_node(void *user, const char *node_json) {
    return goCiplinkScanNode((uintptr_t)user, (char *)node_json);
}

enum CiplinkStatus cl_scan_port(const CiplinkDriver *driver, const char *route, uint16_t port, const char *nodes_json,
                           size_t workers, uintptr_t handle) {
    return ciplink_scan_port(driver, route, port, nodes_json, workers, cl_scan_node, (void *)handle);
}
