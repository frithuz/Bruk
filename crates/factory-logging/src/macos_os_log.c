#include <os/log.h>
#include <os/signpost.h>
#include <stdbool.h>
#include <stdint.h>
#include <sys/sysctl.h>
#include <sys/time.h>
#include <unistd.h>

enum {
    BRUK_LOG_LEVEL_DEBUG = 0,
    BRUK_LOG_LEVEL_INFO = 1,
    BRUK_LOG_LEVEL_DEFAULT = 2,
    BRUK_LOG_LEVEL_ERROR = 3,
    BRUK_LOG_LEVEL_FAULT = 4,
};

static os_log_type_t bruk_map_log_type(uint8_t level) {
    switch (level) {
        case BRUK_LOG_LEVEL_DEBUG:
            return OS_LOG_TYPE_DEBUG;
        case BRUK_LOG_LEVEL_INFO:
            return OS_LOG_TYPE_INFO;
        case BRUK_LOG_LEVEL_ERROR:
            return OS_LOG_TYPE_ERROR;
        case BRUK_LOG_LEVEL_FAULT:
            return OS_LOG_TYPE_FAULT;
        case BRUK_LOG_LEVEL_DEFAULT:
        default:
            return OS_LOG_TYPE_DEFAULT;
    }
}

os_log_t bruk_os_log_create(const char *subsystem, const char *category) {
    return os_log_create(subsystem, category);
}

bool bruk_os_log_is_enabled(os_log_t log, uint8_t level) {
    if (log == NULL) {
        return false;
    }
    return os_log_type_enabled(log, bruk_map_log_type(level));
}

void bruk_os_log_emit(os_log_t log, uint8_t level, const char *message) {
    if (log == NULL || message == NULL) {
        return;
    }
    os_log_with_type(log, bruk_map_log_type(level), "%{public}s", message);
}

uint64_t bruk_os_signpost_begin(os_log_t log, const char *phase) {
    if (log == NULL || phase == NULL) {
        return 0;
    }
    if (__builtin_available(macOS 10.14, *)) {
        os_signpost_id_t spid = os_signpost_id_generate(log);
        os_signpost_interval_begin(log, spid, "boot_phase", "%{public}s", phase);
        return (uint64_t)spid;
    }
    return 0;
}

void bruk_os_signpost_end(os_log_t log, uint64_t spid, const char *phase, const char *detail) {
    if (log == NULL || spid == 0) {
        return;
    }
    if (__builtin_available(macOS 10.14, *)) {
        const char *safe_phase = phase != NULL ? phase : "";
        if (detail != NULL && detail[0] != '\0') {
            os_signpost_interval_end(
                log,
                (os_signpost_id_t)spid,
                "boot_phase",
                "%{public}s %{public}s",
                safe_phase,
                detail
            );
        } else {
            os_signpost_interval_end(
                log,
                (os_signpost_id_t)spid,
                "boot_phase",
                "%{public}s",
                safe_phase
            );
        }
    }
}

void bruk_os_signpost_event(os_log_t log, const char *name, const char *detail) {
    if (log == NULL || name == NULL) {
        return;
    }
    if (__builtin_available(macOS 10.14, *)) {
        if (detail != NULL && detail[0] != '\0') {
            os_signpost_event_emit(
                log,
                OS_SIGNPOST_ID_EXCLUSIVE,
                "boot_event",
                "%{public}s %{public}s",
                name,
                detail
            );
        } else {
            os_signpost_event_emit(
                log,
                OS_SIGNPOST_ID_EXCLUSIVE,
                "boot_event",
                "%{public}s",
                name
            );
        }
    }
}

double bruk_process_age_ms(void) {
    int mib[4] = { CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid() };
    struct kinfo_proc info;
    size_t size = sizeof(info);
    if (sysctl(mib, 4, &info, &size, NULL, 0) != 0 || size == 0) {
        return -1.0;
    }
    struct timeval now;
    if (gettimeofday(&now, NULL) != 0) {
        return -1.0;
    }
    /* Subtract the whole seconds and microseconds before they become doubles, so that the
       milliseconds since the Unix epoch don't cost the difference its precision. */
    double delta = (double)(now.tv_sec - info.kp_proc.p_starttime.tv_sec) * 1000.0
                 + (double)(now.tv_usec - info.kp_proc.p_starttime.tv_usec) / 1000.0;
    return delta >= 0.0 ? delta : 0.0;
}

// The same literal name and generated ID must be used at both ends of an interval.
static void bruk_interval(os_log_t log, uint8_t kind, os_signpost_id_t id, const char *detail) {
    if (__builtin_available(macOS 10.14, *)) {
#define INTERVAL(name) do { \
    if (detail != NULL) { \
        os_signpost_interval_begin(log, id, name, "%{public}s", detail); \
    } else { \
        os_signpost_interval_end(log, id, name); \
    } \
} while (0)
        switch (kind) {
            case 1: INTERVAL("workflow.run"); break;
            case 2: INTERVAL("workflow.step"); break;
            case 3: INTERVAL("chat.turn"); break;
            case 4: INTERVAL("agent.start"); break;
        }
#undef INTERVAL
    }
}

uint64_t bruk_interval_begin(os_log_t log, uint8_t kind, const char *detail) {
    if (__builtin_available(macOS 10.14, *)) {
        if (log != NULL && os_signpost_enabled(log)) {
            os_signpost_id_t id = os_signpost_id_generate(log);
            bruk_interval(log, kind, id, detail);
            return id;
        }
    }
    return 0;
}

void bruk_interval_end(os_log_t log, uint8_t kind, uint64_t id) {
    if (id != 0) {
        bruk_interval(log, kind, id, NULL);
    }
}

bool bruk_macos_version(char *buffer, size_t len) {
    return sysctlbyname("kern.osproductversion", buffer, &len, NULL, 0) == 0;
}
