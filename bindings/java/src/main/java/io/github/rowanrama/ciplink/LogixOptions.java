package io.github.rowanrama.ciplink;

/** Options of {@link LogixDriver}. */
public final class LogixOptions extends DriverOptions<LogixOptions> {
    /** Default options. */
    public LogixOptions() {
    }

    /** Connection size of the Forward Open in bytes, 1 to 65535; above 511 uses a Large Forward Open. Default 4000. */
    public LogixOptions connectionSize(int bytes) {
        return put("connection_size", bytes);
    }

    /** Upload the tag list and data types on {@link Driver#open()}. Default true. */
    public LogixOptions initTags(boolean init) {
        return put("init_tags", init);
    }

    /** Also upload program-scoped tags. Default true. */
    public LogixOptions initProgramTags(boolean init) {
        return put("init_program_tags", init);
    }

    /** Only upload tags whose name starts with this (empty for all, the default). */
    public LogixOptions tagNamespaceFilter(String prefix) {
        return put("tag_namespace_filter", prefix);
    }

    /** Look tags up on first use instead of uploading the whole list. Default false. */
    public LogixOptions lazyTags(boolean lazy) {
        return put("lazy_tags", lazy);
    }

    /** A file to cache the uploaded tag list in, or null (the default). */
    public LogixOptions tagCacheFile(String path) {
        return put("tag_cache_file", path);
    }
}
