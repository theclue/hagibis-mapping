pub mod consumer;
pub mod dispatcher;
pub mod injector_util;
pub mod key_mapper;
pub mod keyboard;

pub use dispatcher::Dispatcher;

/// Test-only mock [`Injector`] shared by the engine test modules. Records each
/// injected call so tests can assert routing, argument passing, edge detection
/// and error propagation without touching platform FFI.
#[cfg(test)]
pub(crate) mod test_util {
    use std::cell::RefCell;

    use crate::backend::Injector;
    use crate::error::Error;

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum Call {
        Key {
            vk: u16,
            down: bool,
        },
        Combo {
            vk: u16,
            modifiers: u8,
        },
        Media {
            key_type: u8,
        },
        System {
            subtype: u16,
            data: i32,
        },
        MouseMove {
            dx: f64,
            dy: f64,
        },
        MouseClick {
            button: u8,
            x: Option<f64>,
            y: Option<f64>,
        },
        MouseScroll {
            dx: f64,
            dy: f64,
        },
    }

    #[derive(Default)]
    pub(crate) struct MockInjector {
        calls: RefCell<Vec<Call>>,
        fail: RefCell<bool>,
    }

    impl MockInjector {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        pub(crate) fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }

        /// When set, every injection method returns an error.
        pub(crate) fn set_fail(&self, fail: bool) {
            *self.fail.borrow_mut() = fail;
        }
    }

    fn mock_error() -> Error {
        Error::Inject("mock injection failure".into())
    }

    impl Injector for MockInjector {
        fn inject_key(&self, virtual_key: u16, down: bool) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::Key {
                vk: virtual_key,
                down,
            });
            Ok(())
        }

        fn inject_key_combo(&self, virtual_key: u16, modifiers: u8) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::Combo {
                vk: virtual_key,
                modifiers,
            });
            Ok(())
        }

        fn inject_media_key(&self, key_type: u8) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::Media { key_type });
            Ok(())
        }

        fn inject_system_event(&self, subtype: u16, data: i32) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::System { subtype, data });
            Ok(())
        }

        fn inject_mouse_move(&self, dx: f64, dy: f64) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::MouseMove { dx, dy });
            Ok(())
        }

        fn inject_mouse_click(
            &self,
            button: u8,
            x: Option<f64>,
            y: Option<f64>,
        ) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls
                .borrow_mut()
                .push(Call::MouseClick { button, x, y });
            Ok(())
        }

        fn inject_mouse_scroll(&self, dx: f64, dy: f64) -> Result<(), Error> {
            if *self.fail.borrow() {
                return Err(mock_error());
            }
            self.calls.borrow_mut().push(Call::MouseScroll { dx, dy });
            Ok(())
        }
    }
}
