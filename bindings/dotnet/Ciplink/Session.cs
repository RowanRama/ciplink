using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Channels;
using System.Threading.Tasks;

namespace Ciplink;

/// <summary>Where a driver's link is (<see cref="Driver.ConnectionState"/>).</summary>
public enum ConnectionState
{
    /// <summary>Never opened, closed, or lost with <see cref="DriverOptions.Reconnect"/> off.</summary>
    Closed = 0,
    /// <summary>Opened and not lost since.</summary>
    Connected = 1,
    /// <summary>Lost; reconnecting in the background. Reads, writes and subscription polls fail at once meanwhile.</summary>
    Reconnecting = 2,
}

/// <summary>A change of a driver's link, raised by <see cref="Driver.ConnectionChanged"/>.</summary>
public sealed class ConnectionEventArgs : EventArgs
{
    internal ConnectionEventArgs(string @event, string? error, int? attempt, TimeSpan? delay, string? commKind = null)
    {
        Event = @event;
        Error = error;
        Attempt = attempt;
        Delay = delay;
        CommKind = commKind;
    }

    /// <summary>"connected", "disconnected" or "reconnecting".</summary>
    public string Event { get; }

    /// <summary>
    /// For "disconnected": the error that lost the link. For "reconnecting": why the link is still down (the loss for
    /// attempt 1, the previous attempt's failure after that).
    /// </summary>
    public string? Error { get; }

    /// <summary>
    /// The kind of that failure when it is a communication failure (see <see cref="Tag.CommKind"/>), else null.
    /// </summary>
    public string? CommKind { get; }

    /// <summary>For "reconnecting": the attempt number, from 1.</summary>
    public int? Attempt { get; }

    /// <summary>For "reconnecting": the wait before this attempt.</summary>
    public TimeSpan? Delay { get; }

    /// <inheritdoc/>
    public override string ToString() => Event switch
    {
        "disconnected" => $"disconnected: {Error}",
        "reconnecting" => $"reconnecting (attempt {Attempt}, after {Delay?.TotalMilliseconds} ms): {Error}",
        _ => Event,
    };

    internal static ConnectionEventArgs Parse(string json)
    {
        JsonNode node = JsonNode.Parse(json)!;
        double? delay = (double?)node["delay"];
        return new ConnectionEventArgs(
            (string?)node["event"] ?? "",
            (string?)node["error"],
            (int?)node["attempt"],
            delay is double s ? TimeSpan.FromSeconds(s) : null,
            (string?)node["comm"]);
    }
}

/// <summary>
/// A driver's connection diagnostics (<see cref="Driver.Stats"/>). Frame counters count what went over the wire (the
/// driver's own Register Session, Forward Open and keep-alive frames included); <see cref="Errors"/> counts requests
/// that failed as a whole.
/// </summary>
public sealed record SessionStats
{
    /// <summary>Where the link is now.</summary>
    public ConnectionState State { get; init; }
    /// <summary>How long the link has been in <see cref="State"/>.</summary>
    public TimeSpan StateDuration { get; init; }
    /// <summary>Request frames sent.</summary>
    public long Requests { get; init; }
    /// <summary>Reply frames received.</summary>
    public long Replies { get; init; }
    /// <summary>Requests that failed as a whole (an error returned, a failed keep-alive or open); per-tag errors do not count.
    /// Modbus: a request that failed on the wire comes back as per-tag errors and shows in Timeouts, CrcErrors and
    /// BadFrames, not here or in LastError.</summary>
    public long Errors { get; init; }
    /// <summary>Request frames that got no reply within the socket timeout.</summary>
    public long Timeouts { get; init; }
    /// <summary>Requests failed without being sent: queue full, past their deadline, made while reconnecting or closing, or made on the session thread.</summary>
    public long Rejected { get; init; }
    /// <summary>Background reconnects that succeeded.</summary>
    public long Reconnects { get; init; }
    /// <summary>Why the link was last lost; null if it never was.</summary>
    public string? LastReconnectCause { get; init; }
    /// <summary>The last error a request failed with; null if none did.</summary>
    public string? LastError { get; init; }
    /// <summary>When <see cref="LastError"/> happened.</summary>
    public DateTimeOffset? LastErrorTime { get; init; }
    /// <summary>Round trip of the last request frame (sent to reply received); null before the first reply.</summary>
    public TimeSpan? RttLast { get; init; }
    /// <summary>Mean round trip of the request frames.</summary>
    public TimeSpan? RttAvg { get; init; }
    /// <summary>Longest round trip of a request frame.</summary>
    public TimeSpan? RttMax { get; init; }
    /// <summary>Requests waiting in the queue now (not counting the one in flight).</summary>
    public long QueueDepth { get; init; }
    /// <summary>How long the oldest queued request has waited; null with an empty queue.</summary>
    public TimeSpan? OldestQueued { get; init; }
    /// <summary>Bytes of the request frames sent (S7comm-plus: the PDUs inside TLS).</summary>
    public long BytesSent { get; init; }
    /// <summary>Bytes of the reply frames received.</summary>
    public long BytesReceived { get; init; }
    /// <summary>Modbus RTU replies with a bad CRC (0 for other drivers).</summary>
    public long CrcErrors { get; init; }
    /// <summary>Modbus replies that were malformed, short, from the wrong unit or not an answer (0 for other drivers).</summary>
    public long BadFrames { get; init; }

    internal static SessionStats Parse(string json)
    {
        JsonNode n = JsonNode.Parse(json)!;
        static TimeSpan? Seconds(JsonNode? v) => (double?)v is double s ? TimeSpan.FromSeconds(s) : null;
        double? errorTime = (double?)n["last_error_time"];
        return new SessionStats
        {
            State = (string?)n["state"] switch
            {
                "connected" => ConnectionState.Connected,
                "reconnecting" => ConnectionState.Reconnecting,
                _ => ConnectionState.Closed,
            },
            StateDuration = Seconds(n["state_seconds"]) ?? TimeSpan.Zero,
            Requests = (long)n["requests"]!,
            Replies = (long)n["replies"]!,
            Errors = (long)n["errors"]!,
            Timeouts = (long)n["timeouts"]!,
            Rejected = (long)n["rejected"]!,
            Reconnects = (long)n["reconnects"]!,
            LastReconnectCause = (string?)n["last_reconnect_cause"],
            LastError = (string?)n["last_error"],
            LastErrorTime = errorTime is double t ? DateTimeOffset.FromUnixTimeMilliseconds((long)(t * 1000)) : null,
            RttLast = Seconds(n["rtt_last"]),
            RttAvg = Seconds(n["rtt_avg"]),
            RttMax = Seconds(n["rtt_max"]),
            QueueDepth = (long)n["queue_depth"]!,
            OldestQueued = Seconds(n["oldest_queued"]),
            BytesSent = (long)n["bytes_sent"]!,
            BytesReceived = (long)n["bytes_received"]!,
            CrcErrors = (long)n["crc_errors"]!,
            BadFrames = (long)n["bad_frames"]!,
        };
    }
}

/// <summary>
/// A running subscription from <see cref="Driver.Subscribe"/>: its tags are read every interval, in the driver's
/// request queue (packed with other callers' reads), and the tags whose value or error changed are delivered
/// through <see cref="Changed"/> and the async enumerator. The first delivery has every tag. A failed read or a lost
/// link is a change to each tag's <see cref="Tag.Error"/> (kind "comm").
/// </summary>
/// <remarks>
/// <see cref="Dispose"/> unsubscribes; once it returns <see cref="Changed"/> is not running and will not be raised
/// again (unless it is called from a <see cref="Changed"/> handler). <see cref="Driver.Close"/> and
/// <see cref="Driver.Dispose"/> end every subscription of that driver.
/// </remarks>
public sealed class Subscription : IDisposable, IAsyncEnumerable<IReadOnlyList<Tag>>
{
    private readonly object _lock = new();
    // changes not yet taken by an enumerator, the latest result per tag, so memory stays bounded by the tag count
    private readonly List<Tag> _pending = new();
    private readonly Dictionary<string, int> _pendingIndex = new();
    private readonly Channel<bool> _signal =
        Channel.CreateBounded<bool>(new BoundedChannelOptions(1) { FullMode = BoundedChannelFullMode.DropWrite });
    private readonly Driver _driver;
    private GCHandle _self;
    private IntPtr _native;
    private bool _closed;

    internal Subscription(Driver driver, IReadOnlyList<string> tags)
    {
        _driver = driver;
        Tags = tags;
        _self = GCHandle.Alloc(this);
    }

    internal IntPtr Self => GCHandle.ToIntPtr(_self);

    internal void Attach(IntPtr native)
    {
        lock (_lock)
        {
            _native = native;
        }
    }

    /// <summary>The subscribed tags, in order.</summary>
    public IReadOnlyList<string> Tags { get; }

    /// <summary>True once disposed, or the driver was closed or disposed.</summary>
    public bool IsClosed
    {
        get
        {
            lock (_lock)
            {
                return _closed;
            }
        }
    }

    /// <summary>
    /// Raised with the changed tags, on the driver's callback thread, one call at a time. Keep handlers short:
    /// the driver's other callbacks wait for them. A handler may call the driver (blocking calls included). An
    /// exception thrown by a handler is written to <see cref="Trace"/> and dropped.
    /// </summary>
    public event Action<IReadOnlyList<Tag>>? Changed;

    /// <summary>
    /// The changes as they come, until the subscription ends. Each item is every tag that changed since the
    /// previous item (the latest result of each), so a slow consumer never falls behind. Use one enumerator at a
    /// time.
    /// </summary>
    public async IAsyncEnumerator<IReadOnlyList<Tag>> GetAsyncEnumerator(CancellationToken cancellationToken = default)
    {
        while (true)
        {
            Tag[]? batch = null;
            lock (_lock)
            {
                if (_pending.Count > 0)
                {
                    batch = _pending.ToArray();
                    _pending.Clear();
                    _pendingIndex.Clear();
                }
                else if (_closed)
                {
                    yield break;
                }
            }
            if (batch is not null)
            {
                yield return batch;
                continue;
            }
            try
            {
                await _signal.Reader.ReadAsync(cancellationToken).ConfigureAwait(false);
            }
            catch (ChannelClosedException)
            {
                // closed: the loop takes what is still pending, then ends
            }
        }
    }

    /// <summary>Unsubscribes. Idempotent.</summary>
    public void Dispose()
    {
        IntPtr native;
        lock (_lock)
        {
            native = _native;
            _native = IntPtr.Zero;
            _closed = true;
        }
        if (native != IntPtr.Zero)
        {
            // waits for an on_changes call in progress, so the GCHandle can be freed after it
            Native.ciplink_subscription_free(native);
        }
        lock (_lock)
        {
            if (_self.IsAllocated)
            {
                _self.Free();
            }
        }
        _signal.Writer.TryComplete();
        _driver.Forget(this);
    }

    private void Deliver(Tag[] changed)
    {
        lock (_lock)
        {
            if (_closed)
            {
                return;
            }
            foreach (Tag tag in changed)
            {
                if (_pendingIndex.TryGetValue(tag.Name, out int i))
                {
                    _pending[i] = tag;
                }
                else
                {
                    _pendingIndex[tag.Name] = _pending.Count;
                    _pending.Add(tag);
                }
            }
        }
        _signal.Writer.TryWrite(true);
        try
        {
            Changed?.Invoke(changed);
        }
        catch (Exception e)
        {
            Trace.TraceError($"ciplink: a Subscription.Changed handler threw: {e}");
        }
    }

    [UnmanagedCallersOnly]
    internal static void OnChanges(IntPtr user, IntPtr resultsJson)
    {
        try
        {
            if (GCHandle.FromIntPtr(user).Target is Subscription s)
            {
                s.Deliver(Values.ParseTags(Marshal.PtrToStringUTF8(resultsJson) ?? "[]"));
            }
        }
        catch (Exception e)
        {
            Trace.TraceError($"ciplink: subscription delivery failed: {e}");
        }
    }
}

/// <summary>One batch of a <see cref="PullSubscription"/>.</summary>
/// <param name="Tags">The tags that changed since the previous batch, in subscription order (every tag the first time).</param>
/// <param name="Dropped">
/// Changes dropped since the previous batch: a tag changed again before its change was taken, so only its latest
/// result is in <paramref name="Tags"/>.
/// </param>
public sealed record SubscriptionBatch(IReadOnlyList<Tag> Tags, long Dropped);

/// <summary>
/// A subscription without callbacks, from <see cref="Driver.SubscribePull"/>: take its changes with
/// <see cref="Next"/>. It holds one pending result per tag, the latest, so a slow caller always gets the current state
/// of every tag and learns from <see cref="SubscriptionBatch.Dropped"/> how many changes it missed. Thread-safe.
/// </summary>
public sealed class PullSubscription : IDisposable
{
    // the longest single native wait, so a waiting Next sees Dispose soon
    private const long SliceMs = 250;

    private readonly SubscriptionHandle _handle;
    private volatile bool _disposed;

    internal PullSubscription(SubscriptionHandle handle, IReadOnlyList<string> tags)
    {
        _handle = handle;
        Tags = tags;
    }

    /// <summary>The subscribed tags, in order.</summary>
    public IReadOnlyList<string> Tags { get; }

    /// <summary>
    /// The next batch of changes, waiting up to <paramref name="timeout"/> for one (<see cref="TimeSpan.Zero"/> does
    /// not wait, <see cref="Timeout.InfiniteTimeSpan"/> waits until a change, the end or <see cref="Dispose"/>); null if
    /// nothing changed in time.
    /// </summary>
    /// <exception cref="CiplinkException">The subscription has ended: its driver was closed or disposed
    /// (<see cref="CiplinkStatus.Comm"/>).</exception>
    /// <exception cref="ObjectDisposedException">The subscription was disposed.</exception>
    public SubscriptionBatch? Next(TimeSpan timeout)
    {
        bool forever = timeout == Timeout.InfiniteTimeSpan;
        long total = forever ? 0 : (long)Math.Max(0, timeout.TotalMilliseconds);
        var clock = Stopwatch.StartNew();
        while (true)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            long left = forever ? SliceMs : Math.Max(0, total - clock.ElapsedMilliseconds);
            // waits in slices so Dispose ends it; the SafeHandle keeps the native subscription alive during a slice
            int status = Native.ciplink_subscription_next(_handle, Math.Min(left, SliceMs), out IntPtr json);
            string? text = Native.TakeString(json);
            if (status == (int)CiplinkStatus.Timeout)
            {
                if (forever || clock.ElapsedMilliseconds < total)
                {
                    continue;
                }
                return null;
            }
            Native.Check(status);
            JsonNode node = JsonNode.Parse(text!)!;
            return new SubscriptionBatch(Values.ParseTags(node["results"]!.ToJsonString()), (long)node["dropped"]!);
        }
    }

    /// <summary>
    /// Unsubscribes. Idempotent. A <see cref="Next"/> waiting on another thread throws
    /// <see cref="ObjectDisposedException"/> within a quarter of a second.
    /// </summary>
    public void Dispose()
    {
        _disposed = true;
        _handle.Dispose();
    }
}

/// <summary>
/// A read or write queued with the native library: its task, completed from the native callback, and its native
/// request handle, which a cancelled token uses to take the request back while it is still queued.
/// </summary>
internal sealed class PendingRequest
{
    internal delegate int Submit(IntPtr user, out IntPtr request);

    private readonly TaskCompletionSource<IReadOnlyList<Tag>> _tcs =
        new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly object _lock = new();
    private CancellationTokenRegistration _registration;
    // the native CiplinkRequest*, until done fires (then freed)
    private IntPtr _request;
    private bool _done;

    /// <summary>
    /// Queues a request: <paramref name="submit"/> gets the user data for the done callback and returns the native
    /// status and request handle. Any failure to queue is a faulted task, as the thread-pool versions of
    /// ReadAsync/WriteAsync gave.
    /// </summary>
    internal static Task<IReadOnlyList<Tag>> Start(Submit submit, CancellationToken cancellationToken)
    {
        if (cancellationToken.IsCancellationRequested)
        {
            return Task.FromCanceled<IReadOnlyList<Tag>>(cancellationToken);
        }
        var pending = new PendingRequest();
        // a strong handle keeps the request alive until the native side calls done, which it does exactly once
        GCHandle handle = GCHandle.Alloc(pending);
        if (cancellationToken.CanBeCanceled)
        {
            pending._registration = cancellationToken.Register(
                static (state, token) => ((PendingRequest)state!).Cancel(token), pending);
        }
        IntPtr request;
        try
        {
            Native.Check(submit(GCHandle.ToIntPtr(handle), out request));
        }
        catch (Exception e)
        {
            // nothing was queued: done will never be called
            handle.Free();
            pending._registration.Dispose();
            return Task.FromException<IReadOnlyList<Tag>>(e);
        }
        lock (pending._lock)
        {
            if (pending._done)
            {
                Native.ciplink_request_free(request);
            }
            else
            {
                pending._request = request;
                if (cancellationToken.IsCancellationRequested)
                {
                    // cancelled while it was being queued
                    Native.ciplink_request_cancel(request);
                }
            }
        }
        return pending._tcs.Task;
    }

    private void Cancel(CancellationToken token)
    {
        _tcs.TrySetCanceled(token);
        lock (_lock)
        {
            if (_request != IntPtr.Zero)
            {
                // still queued: never sent, and done fires with Cancelled (the task is cancelled already)
                Native.ciplink_request_cancel(_request);
            }
        }
    }

    [UnmanagedCallersOnly]
    internal static void OnDone(IntPtr user, int status, IntPtr json)
    {
        GCHandle handle = GCHandle.FromIntPtr(user);
        var pending = (PendingRequest)handle.Target!;
        handle.Free();
        lock (pending._lock)
        {
            pending._done = true;
            Native.ciplink_request_free(pending._request);
            pending._request = IntPtr.Zero;
        }
        try
        {
            string text = Marshal.PtrToStringUTF8(json) ?? "";
            if (status == 0)
            {
                pending._tcs.TrySetResult(Values.ParseTags(text));
            }
            else
            {
                pending._tcs.TrySetException(new CiplinkException((CiplinkStatus)status, text));
            }
        }
        catch (Exception e)
        {
            pending._tcs.TrySetException(e);
        }
        pending._registration.Dispose();
    }
}
