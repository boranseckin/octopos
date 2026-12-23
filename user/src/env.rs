use core::ffi::CStr;

/// The arguments a program was started with.
/// Counting starts after the program name.
///
/// Reading an argument that is not valid UTF-8 panics.
#[derive(Debug, Clone, Copy)]
pub struct Args {
    argc: usize,
    argv: *const *const u8,
}

impl Args {
    /// Constructs a new `Args` from `argc` and `argv`.
    ///
    /// # Safety
    /// `argv` must point to `argc` pointers to null-terminated strings, followed by a null pointer,
    /// all valid for the rest of the program.
    pub(crate) unsafe fn new(argc: usize, argv: *const *const u8) -> Self {
        Self { argc, argv }
    }

    /// Returns the number of arguments after the program name.
    pub fn len(&self) -> usize {
        self.argc.saturating_sub(1)
    }

    /// Returns true if there are no arguments, other than the program name.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads `argv[position]`, where 0 is the program name.
    fn read(&self, position: usize) -> Option<&'static str> {
        if position >= self.argc {
            return None;
        }

        // SAFETY: `position < argc`, and `new`'s caller guarantees that `argv` holds `argc`
        // pointers to null-terminated strings that stay valid for the rest of the program.
        let arg = unsafe { CStr::from_ptr(*self.argv.add(position).cast()) };
        Some(arg.to_str().expect("argument is not valid UTF-8"))
    }

    /// Returns the program name, or empty `str` if `exec` was called with no arguments at all.
    pub fn program(&self) -> &'static str {
        self.read(0).unwrap_or("")
    }

    /// Returns the argument at the `index`. `0` is the first one after the program name.
    pub fn get(&self, index: usize) -> Option<&'static str> {
        self.read(index.checked_add(1)?)
    }

    /// Returns an iterator over arguments after the program name.
    pub fn iter(&self) -> ArgsIter {
        ArgsIter {
            args: *self,
            index: 0,
        }
    }
}

/// Iterator over the arguments after the program name.
#[derive(Debug, Clone)]
pub struct ArgsIter {
    args: Args,
    index: usize,
}

impl Iterator for ArgsIter {
    type Item = &'static str;

    fn next(&mut self) -> Option<Self::Item> {
        let index = self.index;
        self.index += 1;
        self.args.get(index)
    }
}

impl IntoIterator for Args {
    type Item = &'static str;

    type IntoIter = ArgsIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
