## Dynamic Lane-Per-Thread MPSC Queue with Hyaline-Protected Copy-on-Write Lane Registry

The implementation realizes a multiple-producer/single-consumer queue using a dynamic lane-per-thread architecture. Rather than representing the channel as a single shared concurrent queue, the design decomposes the MPSC problem into a set of single-producer/single-consumer lanes. Each live producer thread is assigned one private SPSC lane, and the single consumer drains all currently published lanes. This avoids multi-producer contention on the enqueue fast path: once a thread has acquired its lane, enqueue operations only modify producer-owned state inside that lane and synchronize with the consumer through the lane’s read and write indices.

The main contribution of the design is that the set of producer lanes is not fixed at channel creation time. Lanes are allocated lazily, when a thread first uses a producer handle, and are retired when the last producer handle associated with that thread is dropped or moved away. To support this dynamic lane set without forcing the consumer to take locks or traverse a mutable data structure, the implementation uses a copy-on-write lane table protected by Hyaline-style safe memory reclamation. The concrete SMR mechanism is provided by Seize, which supplies guards for protecting published snapshots and deferred reclamation for old table versions.

At a high level, the channel consists of three cooperating subsystems:

1. a per-thread lane-assignment subsystem, which maps logical thread identifiers to SPSC lanes;
2. a dynamically published lane registry, implemented as a copy-on-write vector of lane handles;
3. a single consumer object that keeps a long-lived Hyaline guard and repeatedly scans the current lane table.

The resulting queue combines a very cheap producer hot path with a consumer-side scan over a stable snapshot of the lane table. Structural modifications to the lane set are relatively rare and are paid for by lane creation and lane retirement, not by every enqueue operation.

## Channel Model

The channel exposes a single receiving endpoint and one or more clonable sending endpoints. Sending endpoints do not themselves permanently own lanes. Instead, a sending endpoint determines the current thread identity on use and obtains the lane associated with that thread for this channel.

All producer handles used on the same thread share the same SPSC lane. A different live thread receives a different lane. This means the number of active lanes is bounded by the number of live producer threads that have touched the channel, rather than by the number of producer handles. This distinction is important: cloning a producer handle does not necessarily create a new lane. A new lane is created only when a producer handle is first used on a thread that does not already have a lane for this channel.

The channel therefore implements a dynamic lane-per-thread MPSC queue:

```text
producer thread 0 ──► lane 0 ──┐
producer thread 1 ──► lane 1 ──┤
producer thread 2 ──► lane 2 ──┤──► single consumer
producer thread k ──► lane k ──┘
```

Each lane is internally an SPSC ring buffer. The producer side of a lane is accessed only by the owning producer thread. The consumer side is accessed only by the single consumer. This permits the lane itself to use the classic two-index SPSC protocol, with no multi-producer compare-and-swap operation on the enqueue path.

## Shared Channel State

The shared state of the channel contains:

* the lane registry;
* the fixed capacity used for newly allocated lanes;
* the thread-to-lane map used to assign and release lanes.

The lane registry is the structure visible to the consumer. It stores the current set of published lanes in a copy-on-write vector. Producers modify this registry only when a new lane is created or when an empty retired lane is finally removed. Ordinary enqueue operations do not touch the lane registry.

The thread-to-lane map is separate from the consumer-visible registry. It maps a monotonically assigned thread identifier to a lane and a producer-reference count. This count records how many producer handles on that thread currently refer to the lane. When the count reaches zero, the lane is not immediately removed from the consumer-visible registry. Instead, it is marked as retired. The consumer later removes it only after it observes that the lane has become empty.

This separation is crucial. A producer may disappear while its lane still contains messages. Immediate removal would make those messages unreachable. Retirement therefore happens in two phases:

1. producer-side release marks the lane as retired;
2. consumer-side cleanup removes the lane only after all pending items have been drained.

## Thread Identity and Lane Assignment

Each thread that uses the channel is assigned a monotonically increasing logical thread identifier. These identifiers are intentionally never reused. This prevents stale producer-side cache entries from being confused with lanes belonging to future threads.

A producer handle contains a small private cache of the last lane it used. The cache stores:

* the thread identifier for which the cached lane is valid;
* a reference-counted handle to the lane.

On each enqueue, the producer obtains the current thread identifier and compares it with the cached identifier. If they match, the cached lane is used immediately. This is the producer hot path.

If they do not match, the producer takes the slow path. The slow path consults the shared thread-to-lane map. If the current thread already has a lane, its producer count is incremented and the lane is returned. Otherwise, a new lane is allocated, inserted into the lane registry, and recorded in the thread-to-lane map with producer count one.

When a producer handle is dropped, or when its cached lane is replaced because the handle is used from another thread, the old lane reference is released through the shared thread-to-lane map. If this was the last producer handle associated with that thread and lane, the lane is moved into the retired-lane list.

The design therefore allows producer handles to move between threads while preserving the lane-per-thread invariant. A handle that migrates does not continue writing into its previous thread’s lane; it detects the thread mismatch, releases the old cached lane, and acquires the lane for the new thread.

## Producer Fast Path

After the first enqueue on a thread, the normal producer path is:

```text
load current thread id
compare with cached thread id
borrow cached lane
enqueue into SPSC ring
```

The slow path is marked cold and kept out of the hot instruction stream. The intended common case is that a producer handle remains on the same thread and repeatedly uses the same cached lane.

The producer fast path has no global lock, no lane-registry traversal, and no modification of the copy-on-write lane table. It performs only local lane operations and the minimal synchronization required by the SPSC ring buffer.

The single-item enqueue operation proceeds as follows:

1. load the producer-owned write index;
2. compute the next ring position;
3. load the consumer-owned read index to check whether the ring is full;
4. if there is space, write the item into the current slot;
5. publish the new write index with release ordering.

The operation returns failure if the lane is full. A variant returns the original item on failure, allowing the caller to retry without losing ownership. Batch operations are also provided: one variant enqueues as many items as fit, while another succeeds only if the whole batch can be inserted.

## SPSC Lane Layout

Each lane is a manually allocated, reference-counted object containing both metadata and ring-buffer storage in a single allocation. The allocation contains:

* a reference count;
* a stable lane identifier;
* the storage size of the ring;
* a producer-owned write index;
* a consumer-owned read index;
* an inline array of ring slots.

The write index and read index are separated onto distinct cache lines. This avoids false sharing between producer and consumer: the producer repeatedly updates the write index, while the consumer repeatedly updates the read index. Keeping these indices on different cache lines prevents the two threads from continuously invalidating each other’s cache lines.

The ring uses one empty slot to distinguish full from empty. If the user requests capacity `C`, the actual storage size is `C + 1`. The lane is empty when `read_index == write_index`. It is full when advancing the write index would make it equal to the read index.

The lane supports both scalar and bulk operations. Bulk operations exploit the fact that the ring buffer is physically contiguous except at wraparound. A batch write may therefore be split into at most two contiguous copies:

```text
case 1: no wraparound

[ ... write .... write+n ... ]

case 2: wraparound

[ second segment ... ][ ... first segment ]
```

The consumer-side slice operations use the same observation. When the occupied region is contiguous, the consumer exposes one slice. When the occupied region wraps around, the consumer exposes two slices. This allows downstream code to process messages in cache-friendly contiguous chunks, avoiding one callback per element when the payload type permits slice-based processing.

## Consumer Model

The consumer is explicitly single-threaded. It owns a cached guarded view of the lane registry and repeatedly scans the lanes in that view.

The consumer supports several operations:

* dequeue a single item from the first non-empty lane;
* consume all available items from all active lanes;
* consume all available items using contiguous slice callbacks;
* consume up to a fixed number of items using slice callbacks;
* test whether all active lanes are empty;
* report the number of currently published producer lanes.

Single-item dequeue scans the lane table from the beginning and returns the first item found. The full-drain operations iterate over all lanes and drain each lane in turn. This preserves per-lane FIFO order. Since each lane corresponds to one producer thread, the design guarantees FIFO order per producer thread, but it does not impose a global FIFO order across different producer threads. Cross-producer ordering is determined by the consumer scan policy.

The scan-from-zero policy is simple and predictable. It mirrors the behavior of static lane-per-producer queues: lower-indexed lanes are checked earlier. This is efficient when the number of lanes is moderate, but it also means fairness depends on the scan policy. A heavily active low-index lane can be observed earlier than later lanes. The design favors throughput and simplicity over sophisticated scheduling.

## Consumer-Side Panic/Exception Safety

The scalar full-drain operation uses a consume guard to maintain lane consistency if the user callback exits abnormally after an item has been removed from the ring but before the final read index is committed.

The consumer reads items from the ring one by one and advances an internal current position. If the whole drain completes normally, the read index is committed to the observed write index. If the callback aborts the operation midway, the guard stores the last safe read position. This ensures that already-moved items are not consumed again, while unprocessed items remain visible to future consumer calls.

The slice-based consumer operations do not move items individually. They expose borrowed contiguous regions and then advance the read index after invoking the callback. These operations are restricted to payload types for which this style of slice exposure is valid.

## Copy-on-Write Lane Registry

The lane registry is implemented as a copy-on-write vector. Readers obtain a protected pointer to the current immutable vector. Writers serialize structural changes with a write lock, allocate a new vector, copy the old contents, apply the modification, and publish the new vector pointer atomically.

The registry is modified in two situations:

1. when a new lane is allocated and appended;
2. when empty retired lanes are removed.

The copy-on-write strategy makes reads lock-free. The consumer can scan an immutable lane table without holding the writer lock and without being affected by concurrent publication of a newer table. Writers pay the cost of copying the lane-handle vector, but lane creation and removal are expected to be much less frequent than enqueue and consume operations.

The registry stores lane handles rather than lane objects directly. Copying the table therefore copies handles, not ring-buffer contents. The actual lane buffers remain stable while referenced by the table, by the thread-to-lane map, by producer caches, or by the retired-lane list.

## Hyaline-Based Snapshot Protection

The copy-on-write vector is protected by Hyaline-style safe memory reclamation. Readers enter the SMR domain and protect the currently published vector pointer before dereferencing it. Writers that replace the vector do not immediately free the old allocation. Instead, they retire it through the active guard, allowing the SMR system to reclaim it only after no reader can still hold a reference to it.

The consumer keeps a long-lived owned guard embedded in the consumer object. This avoids entering and leaving the SMR domain for every drain operation. The guard protects whichever version of the lane table is loaded during a scan. Old table versions remain valid while the guard may still refer to them.

The guarded view is not a frozen copy of the lane table. It contains a guard and a reference to the atomic table pointer. Each time the view is dereferenced, the current pointer is protected and converted into a slice. The important invariant is that any slice obtained from the view remains valid for the duration of the operation because the guard prevents reclamation of the underlying table allocation.

The implementation carefully ensures that the consumer’s guard is destroyed before the shared registry and its SMR collector are destroyed. This lifetime discipline is essential: a guard must not outlive the collector/domain to which it belongs.

## Revision-Based Guard Refresh

A long-lived SMR guard can delay reclamation of retired copy-on-write vectors. If the consumer never refreshes its guard, old lane-table snapshots may remain unreclaimed even though they are no longer reachable from the registry.

A naive approach would refresh the guard periodically or after every operation. This implementation instead uses a structural revision counter. The lane registry increments the revision after every structural change to the lane table: adding a lane or removing retired lanes. The consumer stores the last revision it has acknowledged. After each consume or query operation, the consumer compares the current registry revision with its acknowledged revision. If they differ, the consumer refreshes its Hyaline guard and records the observed revision.

This makes guard refresh proportional to actual lane-table changes rather than to queue operations. In the common case where the set of producer threads is stable, the consumer drains messages without repeatedly unpinning and repinning the SMR guard.

The ordering of this protocol is deliberate. During consumer construction, the revision is read before the initial guard is created. If a concurrent structural modification occurs between the revision read and the initial snapshot, the consumer may start with an acknowledged revision that is behind the registry. That is harmless: the next refresh check observes the mismatch and refreshes. The consumer can be behind, but it should not incorrectly believe it has already acknowledged a future modification.

During normal operation, the consumer reads the registry revision before refreshing the guard. If a new structural modification occurs after that read, the registry revision will become larger and remain detectable on the next check. Thus, the consumer may defer a refresh by one operation, but it does not permanently miss a modification.

## Lane Retirement Protocol

The lifetime of a lane is distinct from the lifetime of a producer handle. A lane may outlive all producers associated with its thread because it can still contain unconsumed items.

When the last producer associated with a thread releases its lane, the lane is inserted into a retired list. It remains present in the consumer-visible lane table. The consumer periodically checks whether there are retired lanes. If so, it examines the retired list and selects only those lanes that are empty. Empty retired lanes are removed from the retired list and from the copy-on-write lane table.

This protocol preserves correctness in the presence of pending messages:

```text
producer disappears
        │
        ▼
lane is marked retired
        │
        ├── if lane still contains items:
        │       keep it published
        │       consumer can still drain it
        │
        └── once lane becomes empty:
                remove it from the registry
                publish a new lane table
                increment registry revision
```

The retired-lane list is protected by a lock because retirement and cleanup are infrequent relative to enqueue and consume operations. A separate atomic retired count allows the consumer to avoid taking the lock when there are no retired lanes. This keeps the common consumer path cheap.

## Memory Ordering

The lane operations use the standard SPSC release/acquire pattern.

On the producer side, the item is written into the ring slot before the write index is published with release ordering. On the consumer side, the write index is loaded with acquire ordering before reading the item. This ensures that the consumer observes the initialized item after seeing the advanced write index.

Similarly, the consumer stores the read index with release ordering after consuming items. The producer loads the read index with acquire ordering when checking for available space. This ensures that the producer does not overwrite slots that the consumer has not yet released.

Within a lane, the producer-owned write index can be read relaxed by the producer, and the consumer-owned read index can be read relaxed by the consumer, because each is modified by only one side. Synchronization is needed only when one side observes the other side’s index.

The copy-on-write lane table uses atomic pointer publication. Writers publish a newly allocated table with acquire-release semantics. Readers protect and load the pointer with acquire semantics through the SMR guard. This ensures that a reader that observes the new table also observes the initialized contents of that table.

The registry revision counter is incremented with release ordering after a structural mutation is published. The consumer reads it with acquire ordering. The revision is not used to protect memory directly; that role belongs to Hyaline. Instead, the revision tells the consumer when it is useful to refresh its guard so that obsolete snapshots can become reclaimable.

## Allocation and Reclamation

The implementation uses single-allocation layouts for both lane buffers and copy-on-write vectors.

Each lane stores its metadata and ring slots in one contiguous allocation. This avoids a second heap allocation for the slot array and improves locality. The lane allocation is manually reference-counted. When the last handle to a lane is destroyed, the lane drains and destroys any remaining live items, then releases the allocation.

The copy-on-write vector also uses a custom allocation containing a small header followed by the vector elements. When a new table is published, the old table is retired through Hyaline and reclaimed later. On final destruction of the copy-on-write vector owner, the currently published table is reclaimed immediately because no future readers can be created from that registry.

This division of responsibility is important:

* Hyaline protects lane-table snapshots.
* Reference counting protects lane objects.
* The retired-lane protocol protects pending messages after producers disappear.

The SMR system is therefore not used to protect individual queue nodes or ring slots. It protects only the dynamically replaced lane table. The data-plane queue operations remain SPSC ring-buffer operations.

## Progress Properties

The enqueue fast path is lock-free with respect to the shared channel registry. Once a lane is cached, a producer does not acquire the lane-map lock or the registry write lock. It only performs bounded SPSC ring-buffer work.

Lane acquisition and release are blocking operations because they access the thread-to-lane map protected by mutual exclusion. This is acceptable because they occur on producer creation, migration, or destruction paths, not on every enqueue.

The lane registry writer path is also serialized. Copy-on-write publication is protected by a write lock, so concurrent structural mutations do not repeatedly fail and retry compare-and-swap operations. The compare-and-swap is still used to publish the new table atomically, but under the writer lock it is expected to succeed immediately.

The consumer is wait-free with respect to individual lane operations in the sense that scanning a fixed snapshot performs bounded work per lane. However, the total cost of a drain operation is proportional to the number of published lanes. This is the fundamental trade-off of lane-per-producer designs: producers avoid contention by giving the consumer responsibility for scanning multiple queues.

## Semantics

The queue provides FIFO ordering per producer thread. Since each thread owns exactly one lane, messages sent by the same thread are consumed in the order they were enqueued into that lane.

The queue does not provide a single global FIFO order across producer threads. The consumer observes lanes according to its scan order. If two producers enqueue concurrently into different lanes, the relative order in which their messages are consumed is determined by the consumer traversal policy, not by real time.

The emptiness check is inherently a point-in-time observation. It scans all currently visible lanes and returns whether they are empty at that moment. A producer may enqueue immediately before, during, or after this scan. Therefore, as with most concurrent queues, an empty result should not be interpreted as a stable global quiescence guarantee unless external synchronization is used.

The active-producer count reports the number of lanes currently published in the lane table. Because retired lanes remain published until they are empty and cleaned up, this value is best understood as the number of active or not-yet-fully-retired lanes visible to the consumer, not simply the number of live producer handles.

## Performance Rationale

The design is optimized for high-throughput producer-side insertion under a stable set of producer threads.

The main performance choices are:

* one SPSC ring per producer thread;
* producer-local last-lane caching;
* cache-line separation of read and write indices;
* inline ring storage in the lane allocation;
* batch enqueue and slice-based consume operations;
* lock-free consumer reads of the lane table;
* copy-on-write structural updates;
* revision-driven Hyaline guard refresh.

The producer hot path avoids global contention almost entirely. There is no shared tail pointer, no multi-producer enqueue CAS, and no per-message allocation. Once a lane exists, the producer writes directly into its ring and publishes a write-index update.

The consumer pays the cost of scanning lanes. This is appropriate for workloads where producer throughput and cache locality are more important than minimizing the latency of finding the next item among many mostly empty lanes. The slice-based consumer API further improves throughput when messages can be processed in contiguous batches.

The copy-on-write lane registry makes dynamic lane management compatible with a fast read-side path. Producers can add lanes at runtime, and the consumer can continue scanning stable snapshots without locking. Hyaline SMR allows old snapshots to be reclaimed safely after the consumer refreshes its guard.

## Overall Design Interpretation

This implementation can be viewed as a dynamic version of a static lane-per-producer MPSC queue. Static lane-per-producer queues usually require the number of producers or lanes to be fixed ahead of time. Here, the lane table grows and shrinks dynamically while preserving the same essential data-plane structure: each producer thread writes to a private SPSC lane, and the consumer drains all lanes.

The central engineering problem is making the lane table dynamic without contaminating the enqueue hot path. The solution is to move dynamism into a separate control plane:

* the data plane consists of SPSC ring-buffer operations;
* the control plane consists of lane acquisition, lane retirement, copy-on-write table publication, and SMR-based reclamation.

This separation is the key idea. Most messages never interact with the dynamic registry machinery. They pass through a cached per-thread lane. The registry and Hyaline machinery are involved only when the set of lanes changes or when the consumer refreshes its protected view.

As a result, the implementation occupies a useful point in the design space: it preserves the high-throughput characteristics of lane-per-producer MPSC queues while providing a more flexible API in which producer threads can appear and disappear dynamically.
