// C helpers of the Go binding: library callbacks that never call Go (except the log callback).
#ifndef CIPLINK_GO_SHIM_H
#define CIPLINK_GO_SHIM_H

#include <stdint.h>
#include "ciplink.h"

// A queue of connection event JSON texts, filled by the driver's callback thread and emptied by a goroutine.
typedef struct cl_queue cl_queue;

cl_queue *cl_queue_new(void);
// Sets the driver's connection callback to push onto q.
enum CiplinkStatus cl_queue_attach(const CiplinkDriver *driver, cl_queue *q);
// The next event (free it with free()), waiting for one; NULL once the queue is closed and empty.
char *cl_queue_next(cl_queue *q);
// Wakes the waiting cl_queue_next; call once no callback can push any more.
void cl_queue_close(cl_queue *q);
void cl_queue_free(cl_queue *q);

// Routes the library's log to the Go function goCiplinkLog with handle as its user data; 0 turns logging off.
enum CiplinkStatus cl_set_log(uintptr_t handle, int32_t level);

// ciplink_scan_port calling the Go function goCiplinkScanNode with handle, on the calling thread.
enum CiplinkStatus cl_scan_port(const CiplinkDriver *driver, const char *route, uint16_t port, const char *nodes_json,
                           size_t workers, uintptr_t handle);

#endif
