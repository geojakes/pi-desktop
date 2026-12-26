//! What a program writes down when a part of it fails.

use std::any::Any;
use std::backtrace::Backtrace;
use std::panic::{self, PanicHookInfo};

/// Logs panics without what they could quote: the text that a program works
/// on can be a prompt, a reply or a key. Then runs `also`.
pub fn log(program: &'static str, also: impl Fn(&PanicHookInfo) + Send + Sync + 'static) {
    panic::set_hook(Box::new(move |info| {
        let at = info.location().map(ToString::to_string);
        let at = at.unwrap_or_default();
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("a thread");
        crate::log!(
            "{program}: {thread} panicked at {at}: {}",
            safe_message(info.payload())
        );
        // Names of functions only.
        eprintln!("{}", Backtrace::force_capture());
        also(info);
    }));
}

fn safe_message(payload: &(dyn Any + Send)) -> &str {
    // Text that is a part of the program.
    if let Some(fixed) = payload.downcast_ref::<&'static str>() {
        return fixed;
    }
    let numbers = |m: &&String| m.starts_with("index out of bounds: ");
    let message = payload.downcast_ref::<String>().filter(numbers);
    message.map_or("(message left out)", String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(f: impl FnOnce() + panic::UnwindSafe) -> String {
        let payload = panic::catch_unwind(f).unwrap_err();
        safe_message(&*payload).to_owned()
    }

    #[test]
    fn a_panic_does_not_quote_the_text_it_was_about() {
        let secret = String::from("sk-ä-secret");
        let end = secret.len() - 8;
        assert_eq!(message(|| panic!("fixed")), "fixed");
        assert_eq!(message(|| panic!("key {secret}")), "(message left out)");
        assert_eq!(
            message(|| drop(secret[..end].to_owned())),
            "(message left out)"
        );
        let refused: Result<u32, String> = std::hint::black_box(Err("sk-secret".into()));
        assert_eq!(
            message(|| assert_eq!(refused.unwrap(), 1)),
            "(message left out)"
        );
        let (list, i) = (vec![1], std::hint::black_box(4));
        assert_eq!(
            message(move || assert_eq!(list[i], 1)),
            "index out of bounds: the len is 1 but the index is 4"
        );
    }
}
