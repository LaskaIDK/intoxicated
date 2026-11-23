// switches.h: reading an environment switch that inherited code read under a
// CORDIAL_* name and Intoxicated's own code reads under INTOXICATED_*.
//
// AGENTS.md: replaced code takes the INTOXICATED_ name. The old name is not
// read any more, but a run that still sets it is told so once per read,
// the same notice `crates/intoxicated-runtime/src/android/mod.rs`'s
// `warn_if_renamed` gives for the switches renamed on the Rust side.
#pragma once

#include <cstdio>
#include <cstdlib>

/// `getenv(now)`; when only `old` is set, says so on stderr and answers null.
inline const char* intoxicated_switch(const char* now, const char* old) {
    const char* value = std::getenv(now);
    if (value == nullptr && old != nullptr && std::getenv(old) != nullptr) {
        std::fprintf(stderr, "[intoxicated] %s is now %s; the old name is ignored\n", old, now);
    }
    return value;
}
