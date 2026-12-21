//! Panic isolation for third-party parsers and decoders.
//!
//! A malformed input can make a dependency panic (for example yaxpeax-arm
//! trying to build an out-of-range register). Those panics must not abort a
//! whole comparison or print a noisy panic report to stderr, so callers wrap
//! the risky operation in [`catch_silent`]. The panic hook is filtered only on
//! the thread that is inside the guarded call; unrelated panics still use the
//! previously installed hook.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

thread_local! {
    static SUPPRESS_PANIC_OUTPUT: Cell<bool> = const { Cell::new(false) };
}

fn install_panic_filter() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let suppressed = SUPPRESS_PANIC_OUTPUT.try_with(Cell::get).unwrap_or(false);
            if !suppressed {
                previous(info);
            }
        }));
    });
}

/// Runs `operation`, catching an unwind and suppressing the panic hook output
/// for that thread while it runs.
pub(crate) fn catch_silent<T>(operation: impl FnOnce() -> T) -> std::result::Result<T, ()> {
    install_panic_filter();
    struct Reset {
        previous: bool,
    }
    impl Drop for Reset {
        fn drop(&mut self) {
            SUPPRESS_PANIC_OUTPUT.with(|flag| flag.set(self.previous));
        }
    }
    let previous = SUPPRESS_PANIC_OUTPUT.with(|flag| flag.replace(true));
    let _reset = Reset { previous };
    catch_unwind(AssertUnwindSafe(operation)).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_panics_and_restores_the_hook_flag() {
        assert!(catch_silent(|| panic!("simulated parser panic")).is_err());
        assert!(!SUPPRESS_PANIC_OUTPUT.with(Cell::get));
    }
}
