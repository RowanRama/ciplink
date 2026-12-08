package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.ref.WeakReference;
import java.nio.file.Files;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Flow;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.stream.Collectors;
import org.junit.jupiter.api.Test;

/** The session API: real async requests, packing, cancel, subscriptions, connection events, stats, limits, log. */
class SessionTest {
    private final Sim sim = Sim.logix();

    private LogixDriver openPlc(LogixOptions options) {
        LogixDriver plc = new LogixDriver(sim.address, options);
        plc.open();
        return plc;
    }

    private LogixDriver openPlc() {
        return openPlc(new LogixOptions());
    }

    /** Runs {@code body} with every reply of the Logix simulator delayed, then clears the fault. */
    private void withDelay(int ms, ThrowingRunnable body) throws Exception {
        sim.command("{\"cmd\": \"fault\", \"fault\": {\"delay_ms\": " + ms + "}}");
        try {
            body.run();
        } finally {
            sim.command("{\"cmd\": \"clear_faults\"}");
        }
    }

    @FunctionalInterface
    interface ThrowingRunnable {
        void run() throws Exception;
    }

    private static <T> T get(CompletableFuture<T> f) throws Exception {
        return f.get(Sim.LONG.toMillis(), TimeUnit.MILLISECONDS);
    }

    private static <T> T get0(CompletableFuture<T> f) {
        try {
            return get(f);
        } catch (Exception e) {
            throw new IllegalStateException(e);
        }
    }

    private static Throwable failure(CompletableFuture<?> f) {
        ExecutionException e = assertThrows(ExecutionException.class, () -> get(f));
        return e.getCause();
    }

    private static List<Object> values(List<Tag> tags) {
        return tags.stream().map(Tag::value).collect(Collectors.toList());
    }

    @Test
    void readAsyncReturnsAtOnceAndConcurrentReadsArePacked() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write(Map.entry("uint1", 11), Map.entry("usint1", (short) 22));
            withDelay(50, () -> {
                long before = sim.requests();
                List<CompletableFuture<List<Tag>>> futures = new ArrayList<>();
                for (int i = 0; i < 40; i++) {
                    futures.add(i % 2 == 0 ? plc.readAsync("uint1") : plc.readAsync("usint1", "uint1"));
                }
                // queued, not run on a pool thread: nothing can be back before the 50 ms delay
                assertFalse(futures.get(0).isDone());
                for (int i = 0; i < futures.size(); i++) {
                    List<Tag> r = get(futures.get(i));
                    r.forEach(t -> assertTrue(t.isOk(), t::toString));
                    assertEquals(i % 2 == 0 ? List.of(11L) : List.of(22L, 11L), values(r));
                }
                long sent = sim.requests() - before;
                assertTrue(sent < 40, "40 reads queued together took " + sent + " requests");
            });
        }
    }

    @Test
    void writeAsyncThenReadAsyncReadsTheWrite() throws Exception {
        try (LogixDriver plc = openPlc()) {
            for (int value = 1; value <= 3; value++) {
                // queued back to back without waiting: the read runs after the write
                CompletableFuture<List<Tag>> write = plc.writeAsync(Map.entry("uint1", value),
                    Map.entry("usint1", value + 10));
                CompletableFuture<List<Tag>> read = plc.readAsync("uint1", "usint1");
                get(write).forEach(t -> assertTrue(t.isOk(), t::toString));
                assertEquals(List.of((long) value, (long) value + 10), values(get(read)));
            }
        }
    }

    @Test
    void asyncFailuresAreFailedFutures() throws Exception {
        try (LogixDriver plc = openPlc()) {
            assertFalse(get(plc.readAsync("no_such_tag")).get(0).isOk());
        }
        LogixDriver closed = new LogixDriver(sim.address);
        closed.close();
        assertInstanceOf(IllegalStateException.class, failure(closed.readAsync("uint1")));
        assertInstanceOf(IllegalStateException.class, failure(closed.writeAsync("uint1", 1)));
    }

    @Test
    void cancellingAQueuedWriteTakesItBackAndAReadInFlightFinishes() throws Exception {
        try (LogixDriver plc = openPlc()) {
            long before = plc.read("dint_ary[6]").longValue();
            // a long hold, so queueing and cancelling the write fits in it even on a slow machine (JIT on first use)
            withDelay(2000, () -> {
                long sent = sim.requests();
                CompletableFuture<List<Tag>> read = plc.readAsync("dint1");
                Sim.waitFor(() -> sim.requests() > sent, "the read to reach the simulator");
                // the read is in flight (held by the delay), so the write waits in the queue behind it
                CompletableFuture<List<Tag>> write = plc.writeAsync("dint_ary[6]", before + 1);
                assertTrue(write.cancel(true));
                assertThrows(CancellationException.class, () -> get(write));
                assertTrue(get(read).get(0).isOk());
            });
            assertEquals(before, plc.read("dint_ary[6]").longValue());
        }
    }

    @Test
    void theLibraryHasTheWrapperAbiAndAMismatchSaysSo() throws Exception {
        assertEquals(Ciplink.WRAPPER_ABI_VERSION, Ciplink.abiVersion());
        String header = Files.readString(Sim.REPO.resolve("crates/ciplink-ffi/include/ciplink.h"));
        assertTrue(header.contains("#define CIPLINK_ABI_VERSION " + Ciplink.WRAPPER_ABI_VERSION));
        Ciplink.ensureAbi();
        UnsupportedException e = assertThrows(UnsupportedException.class,
            () -> Ciplink.checkAbi(Ciplink.WRAPPER_ABI_VERSION + 1, Ciplink.WRAPPER_ABI_VERSION));
        assertEquals("ciplink native library ABI " + (Ciplink.WRAPPER_ABI_VERSION + 1) + ", wrapper expects "
            + Ciplink.WRAPPER_ABI_VERSION, e.getMessage());
    }

    @Test
    void aPullSubscriptionGivesBatchesUntilTheDriverCloses() {
        LogixDriver plc = openPlc();
        PullSubscription sub = plc.subscribePull(List.of("dint_ary[4]", "int1"), Duration.ofMillis(20));
        SubscriptionBatch first = sub.next(Sim.LONG);
        assertEquals(List.of("dint_ary[4]", "int1"), first.tags().stream().map(Tag::name)
            .collect(Collectors.toList()));
        assertEquals(0, first.dropped());
        long before = first.tags().get(0).longValue();
        assertNull(sub.next(Duration.ZERO));
        plc.write("dint_ary[4]", before + 1);
        Sim.waitFor(() -> {
            SubscriptionBatch b = sub.next(Sim.LONG);
            return b != null && b.tags().stream().anyMatch(t -> t.name().equals("dint_ary[4]")
                && t.longValue() == before + 1);
        }, "the written value");
        plc.write("dint_ary[4]", before);
        plc.close();
        assertThrows(CommException.class, () -> {
            while (sub.next(null) != null) {
                // the batches before the end
            }
        });
        sub.close();
        assertThrows(IllegalStateException.class, () -> sub.next(Duration.ZERO));
    }

    @Test
    void closingAPullSubscriptionEndsANextWaitingForever() throws Exception {
        try (LogixDriver plc = openPlc()) {
            PullSubscription sub = plc.subscribePull(List.of("dint_ary[4]"), Duration.ofMillis(20));
            assertNotNull(sub.next(Sim.LONG));
            CompletableFuture<SubscriptionBatch> waiting = CompletableFuture.supplyAsync(() -> sub.next(null));
            Sim.waitFor(() -> sub.handle.users() == 1, "next waiting in the library");
            sub.close();
            assertInstanceOf(IllegalStateException.class, failure(waiting));
        }
    }

    @Test
    void theLogListenerGetsTheHexDumpUntilRemoved() {
        ConcurrentLinkedQueue<String> lines = new ConcurrentLinkedQueue<>();
        Ciplink.setLogListener((level, target, message) -> {
            if (level == LogLevel.DEBUG && "ciplink::traffic".equals(target)) {
                lines.add(message);
            }
        }, LogLevel.DEBUG);
        try (LogixDriver plc = openPlc(new LogixOptions().hexDump(true))) {
            assertTrue(plc.read("dint1").isOk());
            Sim.waitFor(() -> lines.stream().anyMatch(l -> l.contains(sim.address) && l.contains(">>>")),
                "a hex dump line");
        } finally {
            Ciplink.setLogListener(null, LogLevel.OFF);
        }
        int count = lines.size();
        try (LogixDriver plc = openPlc(new LogixOptions().hexDump(true))) {
            assertTrue(plc.read("dint1").isOk());
        }
        assertEquals(count, lines.size());
        assertEquals(Status.INVALID_ARGUMENT.ordinal(), CiplinkLib.LIB.ciplink_set_log_callback(null, null, 9));
    }

    @Test
    void syncCallersOnManyThreadsShareOneDriver() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write(Map.entry("uint1", 5), Map.entry("usint1", (short) 6));
            List<CompletableFuture<List<Tag>>> all = new ArrayList<>();
            for (int i = 0; i < 32; i++) {
                boolean both = i % 2 == 0;
                all.add(CompletableFuture.supplyAsync(() -> both ? plc.read("uint1", "usint1")
                    : plc.read(List.of("usint1"))));
            }
            for (int i = 0; i < all.size(); i++) {
                assertEquals(i % 2 == 0 ? List.of(5L, 6L) : List.of(6L), values(get(all.get(i))));
            }
        }
    }

    @Test
    void subscribeCallsTheListenerWithOnlyTheChangedTags() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write(Map.entry("uint1", 100), Map.entry("usint1", (short) 200));
            BlockingQueue<SubscriptionBatch> batches = new LinkedBlockingQueue<>();
            Subscription sub = plc.subscribe(List.of("uint1", "usint1"), Duration.ofMillis(50), batches::add);
            assertEquals(List.of("uint1", "usint1"), sub.tags());
            SubscriptionBatch first = batches.poll(10, TimeUnit.SECONDS);
            assertEquals(List.of(100L, 200L), values(first.tags()));

            plc.write("uint1", 101);
            SubscriptionBatch next = batches.poll(10, TimeUnit.SECONDS);
            assertEquals(1, next.tags().size());
            assertEquals("uint1", next.tags().get(0).name());
            assertEquals(101L, next.tags().get(0).value());

            sub.close();
            assertTrue(sub.isClosed());
            batches.clear();
            plc.write("uint1", 102);
            // the subscription's thread has ended, so nothing can be added any more
            assertTrue(batches.isEmpty(), "listener called after close");
        }
    }

    @Test
    void aListenerCanCallTheDriver() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write("usint1", (short) 9);
            BlockingQueue<Tag> reads = new LinkedBlockingQueue<>();
            try (Subscription sub = plc.subscribe(List.of("uint1"), Duration.ofMillis(50),
                b -> reads.add(plc.read("usint1")))) {
                assertEquals(9L, reads.poll(10, TimeUnit.SECONDS).value());
                assertFalse(sub.isClosed());
            }
        }
    }

    @Test
    void aSubscriptionIsAFlowPublisherThatCompletesWhenTheDriverDisconnects() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write("uint1", 1);
            Subscription sub = plc.subscribe(List.of("uint1"), Duration.ofMillis(50));
            BlockingQueue<Object> seen = new LinkedBlockingQueue<>();
            sub.subscribe(new Flow.Subscriber<SubscriptionBatch>() {
                private Flow.Subscription s;

                @Override
                public void onSubscribe(Flow.Subscription subscription) {
                    s = subscription;
                    s.request(1);
                }

                @Override
                public void onNext(SubscriptionBatch item) {
                    seen.add(item.tags().get(0).value());
                    s.request(1);
                }

                @Override
                public void onError(Throwable throwable) {
                    seen.add(throwable);
                }

                @Override
                public void onComplete() {
                    seen.add("complete");
                }
            });
            assertEquals(1L, seen.poll(10, TimeUnit.SECONDS));
            plc.write("uint1", 2);
            assertEquals(2L, seen.poll(10, TimeUnit.SECONDS));
            plc.disconnect(); // ends the subscription: the subscriber completes
            assertEquals("complete", seen.poll(10, TimeUnit.SECONDS));
            assertTrue(sub.isClosed());

            // a subscriber of an ended subscription gets the latest values, then completes
            List<Object> late = new ArrayList<>();
            sub.subscribe(new Flow.Subscriber<SubscriptionBatch>() {
                @Override
                public void onSubscribe(Flow.Subscription subscription) {
                    subscription.request(Long.MAX_VALUE);
                }

                @Override
                public void onNext(SubscriptionBatch item) {
                    late.add(item.tags().get(0).value());
                }

                @Override
                public void onError(Throwable throwable) {
                    late.add(throwable);
                }

                @Override
                public void onComplete() {
                    late.add("complete");
                }
            });
            assertEquals(List.of(2L, "complete"), late);

            plc.open(); // the driver can be opened again
            assertTrue(get(plc.readAsync("uint1")).get(0).isOk());
        }
    }

    @Test
    void aFlowSubscriberBlockedOnAnotherThreadNeverHoldsUpTheListeners() throws Exception {
        try (LogixDriver plc = openPlc()) {
            plc.write("uint1", 1);
            BlockingQueue<Long> heard = new LinkedBlockingQueue<>();
            try (Subscription sub = plc.subscribe(List.of("uint1"), Duration.ofMillis(20),
                b -> heard.add(b.tags().get(0).longValue()))) {
                assertEquals(1L, heard.poll(10, TimeUnit.SECONDS));
                CompletableFuture<Flow.Subscription> subscribed = new CompletableFuture<>();
                CountDownLatch inOnNext = new CountDownLatch(1);
                CountDownLatch release = new CountDownLatch(1);
                sub.subscribe(new Flow.Subscriber<SubscriptionBatch>() {
                    @Override
                    public void onSubscribe(Flow.Subscription subscription) {
                        subscribed.complete(subscription);
                    }

                    @Override
                    public void onNext(SubscriptionBatch item) {
                        inOnNext.countDown();
                        try {
                            release.await();
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                        }
                    }

                    @Override
                    public void onError(Throwable throwable) {
                    }

                    @Override
                    public void onComplete() {
                    }
                });
                // the snapshot is pending, so onNext runs on the requesting pool thread and blocks there
                CompletableFuture<Void> requester = CompletableFuture.runAsync(() -> get0(subscribed).request(1));
                assertTrue(inOnNext.await(10, TimeUnit.SECONDS));
                plc.write("uint1", 2);
                assertEquals(2L, heard.poll(10, TimeUnit.SECONDS));
                plc.write("uint1", 3);
                assertEquals(3L, heard.poll(10, TimeUnit.SECONDS));
                release.countDown();
                get(requester);
            }
        }
    }

    @Test
    void aFlowSubscriberCanCloseTheSubscriptionFromOnNext() throws Exception {
        try (LogixDriver plc = openPlc()) {
            BlockingQueue<SubscriptionBatch> first = new LinkedBlockingQueue<>();
            Subscription sub = plc.subscribe(List.of("uint1"), Duration.ofMillis(20), first::add);
            assertNotNull(first.poll(10, TimeUnit.SECONDS));
            BlockingQueue<Object> seen = new LinkedBlockingQueue<>();
            sub.subscribe(new Flow.Subscriber<SubscriptionBatch>() {
                @Override
                public void onSubscribe(Flow.Subscription subscription) {
                    seen.add("subscribed");
                    subscription.request(1);
                }

                @Override
                public void onNext(SubscriptionBatch item) {
                    seen.add("next");
                    sub.close();
                }

                @Override
                public void onError(Throwable throwable) {
                    seen.add(throwable);
                }

                @Override
                public void onComplete() {
                    seen.add("complete");
                }
            });
            assertEquals("subscribed", seen.poll(10, TimeUnit.SECONDS));
            assertEquals("next", seen.poll(10, TimeUnit.SECONDS));
            assertEquals("complete", seen.poll(10, TimeUnit.SECONDS));
            assertTrue(sub.isClosed());
        }
    }

    private Subscription subscribeOnADroppedDriver(List<WeakReference<LogixDriver>> ref, BlockingQueue<Long> heard) {
        LogixDriver plc = openPlc();
        ref.add(new WeakReference<>(plc));
        return plc.subscribe(List.of("uint1"), Duration.ofMillis(20), b -> heard.add(b.tags().get(0).longValue()));
    }

    private PullSubscription pullOnADroppedDriver(List<WeakReference<LogixDriver>> ref) {
        LogixDriver plc = openPlc();
        ref.add(new WeakReference<>(plc));
        return plc.subscribePull(List.of("uint1"), Duration.ofMillis(20));
    }

    @Test
    void subscriptionsKeepTheirDriverReachable() throws Exception {
        try (LogixDriver writer = openPlc()) {
            writer.write("uint1", 1);
            List<WeakReference<LogixDriver>> refs = new ArrayList<>();
            BlockingQueue<Long> heard = new LinkedBlockingQueue<>();
            Subscription sub = subscribeOnADroppedDriver(refs, heard);
            PullSubscription pull = pullOnADroppedDriver(refs);
            try {
                assertEquals(1L, heard.poll(10, TimeUnit.SECONDS));
                assertNotNull(pull.next(Sim.LONG));
                for (int i = 0; i < 3; i++) {
                    System.gc();
                }
                writer.write("uint1", 2);
                assertEquals(2L, heard.poll(10, TimeUnit.SECONDS));
                Sim.waitFor(() -> {
                    SubscriptionBatch b = pull.next(Sim.LONG);
                    return b != null && b.tags().get(0).longValue() == 2;
                }, "the pull subscription's change");
                assertFalse(sub.isClosed());
            } finally {
                sub.close();
                pull.close();
                for (WeakReference<LogixDriver> r : refs) {
                    LogixDriver plc = r.get();
                    if (plc != null) {
                        plc.close();
                    }
                }
            }
        }
    }

    @Test
    void connectionListenersHearALostLinkAndTheReconnect() throws Exception {
        BlockingQueue<ConnectionEvent> events = new LinkedBlockingQueue<>();
        try (LogixDriver plc = new LogixDriver(sim.address, new LogixOptions().reconnectMin(Duration.ofMillis(20)))) {
            Thread[] callbackThread = {null};
            plc.addConnectionListener(e -> {
                callbackThread[0] = Thread.currentThread();
                events.add(e);
            });
            assertEquals(ConnectionState.CLOSED, plc.getConnectionState());
            plc.open();
            ConnectionEvent e = events.poll(10, TimeUnit.SECONDS);
            assertEquals(ConnectionEvent.Type.CONNECTED, e.type());
            assertEquals(ConnectionState.CONNECTED, plc.getConnectionState());

            sim.command("{\"cmd\": \"fault\", \"fault\": {\"close_connections\": true}}");
            assertThrows(CommException.class, () -> plc.read("uint1"));

            e = events.poll(10, TimeUnit.SECONDS);
            assertEquals(ConnectionEvent.Type.DISCONNECTED, e.type());
            assertFalse(e.error().isEmpty());
            assertEquals(CommKind.LOST, e.commKind());
            String lostBecause = e.error();
            e = events.poll(10, TimeUnit.SECONDS);
            assertEquals(ConnectionEvent.Type.RECONNECTING, e.type());
            assertEquals(1, e.attempt());
            assertEquals(Duration.ofMillis(20), e.delay());
            assertEquals(lostBecause, e.error()); // the cause of attempt 1: the loss
            e = events.poll(10, TimeUnit.SECONDS);
            assertEquals(ConnectionEvent.Type.CONNECTED, e.type());
            assertNotNull(callbackThread[0]);

            Sim.waitFor(() -> plc.getConnectionState() == ConnectionState.CONNECTED, "Connected state");
            assertTrue(plc.read("uint1").isOk());

            plc.disconnect();
            assertEquals(ConnectionState.CLOSED, plc.getConnectionState());
            assertNull(events.poll(200, TimeUnit.MILLISECONDS), "disconnect sent an event");
        }
    }

    @Test
    void statsCountRequestsATimeoutAndAReconnect() {
        try (LogixDriver plc = openPlc(new LogixOptions().socketTimeout(Duration.ofMillis(300))
            .reconnectMin(Duration.ofMillis(20)).hexDump(true))) {
            assertTrue(plc.read("uint1").isOk());
            SessionStats s = plc.stats();
            assertEquals(ConnectionState.CONNECTED, s.state());
            assertTrue(s.requests() > 0 && s.replies() == s.requests() && s.bytesSent() > 0, s::toString);
            assertTrue(s.rttAvg().compareTo(s.rttMax()) <= 0);
            assertEquals(0, s.errors());
            assertEquals(0, s.reconnects());
            assertNull(s.lastError());
            assertNull(s.oldestQueued());

            // the dropped reply times out, fails the read and loses the link, which reconnects
            sim.command("{\"cmd\": \"fault\", \"fault\": {\"drop_replies\": 1}}");
            CommException e = assertThrows(CommException.class, () -> plc.read("uint1"));
            s = plc.stats();
            assertEquals(1, s.errors());
            assertEquals(1, s.timeouts());
            assertEquals(e.getMessage(), s.lastError());
            assertNotNull(s.lastErrorTime());
            assertNotNull(s.lastReconnectCause());
            Sim.waitFor(() -> plc.stats().reconnects() == 1, "the reconnect");

            plc.resetStats();
            assertEquals(0, plc.stats().requests());
            assertEquals(0, plc.stats().reconnects());
        }
    }

    @Test
    void maxQueueOfZeroIsRefused() {
        // it would refuse every request, open() included
        InvalidArgumentException e = assertThrows(InvalidArgumentException.class,
            () -> new LogixDriver(sim.address, new LogixOptions().maxQueue(0)));
        assertTrue(e.getMessage().contains("max_queue"), e.getMessage());
    }

    @Test
    void requestDeadlineFailsARequestThatWaitedTooLongUnsent() throws Exception {
        try (LogixDriver plc = openPlc(new LogixOptions().requestDeadline(Duration.ofMillis(200)))) {
            withDelay(1000, () -> {
                // the write runs alone for at least 1 s; the read queued behind it waits that long
                CompletableFuture<List<Tag>> write = plc.writeAsync("uint1", 5);
                CompletableFuture<List<Tag>> read = plc.readAsync("uint1");
                assertTrue(get(write).get(0).isOk());
                Throwable e = failure(read);
                assertInstanceOf(CommException.class, e);
                assertTrue(e.getMessage().startsWith("request waited longer than its deadline"), e.getMessage());
            });
        }
    }

    @Test
    void requestsFailFastWhileReconnecting() {
        // a refused reconnect keeps the driver reconnecting
        try (LogixDriver plc = openPlc(new LogixOptions().reconnectMin(Duration.ofSeconds(5))
            .reconnectMax(Duration.ofSeconds(5)))) {
            sim.command("{\"cmd\": \"fault\", \"fault\": {\"close_connections\": true}}");
            assertThrows(CommException.class, () -> plc.read("uint1"));
            Sim.waitFor(() -> plc.getConnectionState() == ConnectionState.RECONNECTING, "Reconnecting state");
            CommException e = assertThrows(CommException.class, () -> plc.read("uint1"));
            assertTrue(e.getMessage().startsWith("not connected, reconnecting"), e.getMessage());
            plc.disconnect(); // stops reconnecting
            assertEquals(ConnectionState.CLOSED, plc.getConnectionState());
        }
    }

    @Test
    void disconnectWithPendingWorkFailsTheQueuedRequests() throws Exception {
        try (LogixDriver plc = openPlc()) {
            Subscription[] sub = {null};
            // a long hold, so subscribing and queueing fit in it (disconnect lets the read in flight finish)
            withDelay(2000, () -> {
                long before = sim.requests();
                CompletableFuture<List<Tag>> inFlight = plc.readAsync("uint1");
                // only a request the simulator has received is in flight; until then disconnect may fail it as queued
                Sim.waitFor(() -> sim.requests() > before, "the read to reach the simulator");
                // subscribed now, so its first poll queues behind the read instead of delaying it
                sub[0] = plc.subscribe(List.of("usint1"), Duration.ofSeconds(10));
                CompletableFuture<List<Tag>> queuedWrite = plc.writeAsync("uint1", 1);
                CompletableFuture<List<Tag>> queuedRead = plc.readAsync("uint1");
                plc.disconnect();

                assertTrue(get(inFlight).get(0).isOk());
                for (CompletableFuture<List<Tag>> queued : List.of(queuedWrite, queuedRead)) {
                    Throwable e = failure(queued);
                    assertInstanceOf(CommException.class, e);
                    assertTrue(e.getMessage().contains("driver closed"), e.getMessage());
                }
            });
            assertTrue(sub[0].isClosed());
            plc.open(); // the driver can be opened again
            assertTrue(get(plc.readAsync("uint1")).get(0).isOk());
        }
    }

    @Test
    void closeWithPendingWorkCompletesEveryFuture() throws Exception {
        LogixDriver plc = openPlc();
        List<CompletableFuture<List<Tag>>> futures = new ArrayList<>();
        withDelay(200, () -> {
            for (int i = 0; i < 5; i++) {
                futures.add(plc.readAsync("uint1"));
                futures.add(plc.writeAsync("uint1", i));
            }
            plc.close();
            for (CompletableFuture<List<Tag>> f : futures) {
                try {
                    get(f);
                } catch (ExecutionException e) {
                    assertInstanceOf(CommException.class, e.getCause());
                }
            }
        });
        assertTrue(futures.stream().anyMatch(CompletableFuture::isCompletedExceptionally));
    }

    @Test
    void slcAsyncAndSubscriptionsWork() throws Exception {
        try (SlcDriver slc = new SlcDriver(Sim.slc().address)) {
            slc.open();
            assertTrue(get(slc.writeAsync("N7:0", 42)).get(0).isOk());
            CompletableFuture<List<Tag>> a = slc.readAsync("N7:0");
            CompletableFuture<List<Tag>> b = slc.readAsync("N7:0", "N7:1");
            assertEquals(42L, get(a).get(0).value());
            assertEquals(42L, get(b).get(0).value());

            BlockingQueue<SubscriptionBatch> batches = new LinkedBlockingQueue<>();
            try (Subscription sub = slc.subscribe(List.of("N7:0"), Duration.ofMillis(50), batches::add)) {
                assertEquals(42L, batches.poll(10, TimeUnit.SECONDS).tags().get(0).value());
                assertSame(ConnectionState.CONNECTED, slc.getConnectionState());
                assertFalse(sub.isClosed());
            }
        }
    }
}
