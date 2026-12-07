use std::any::Any;
use std::backtrace::Backtrace;
use std::cell::RefCell;

thread_local! {
    static LAST_STACK: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn record_panic_stacks() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        LAST_STACK.set(Backtrace::force_capture().to_string());
        previous(info);
    }));
}

pub fn reason(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("unknown panic")
}

pub fn last_stack() -> String {
    LAST_STACK.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caught_panic_keeps_its_reason_and_stack() {
        record_panic_stacks();
        let panic = std::panic::catch_unwind(|| panic!("boom {}", 1)).expect_err("panics");
        assert_eq!(reason(panic.as_ref()), "boom 1");
        assert!(!last_stack().is_empty());
    }
}
