//! Small inline storage used by ruse's internal hot paths.
//!
//! The crate is internal to ruse. It provides two small safe abstractions:
//! [`InlineAny`], type-erased owned values that stay inline when small, and
//! [`InlineFuture`], a future that stores small concrete futures inline
//! instead of boxing them.
#![allow(unsafe_code)]
#![allow(clippy::inline_always)]
#![allow(clippy::box_collection)]

use std::{
    any::{Any, TypeId},
    future::Future,
    marker::PhantomPinned,
    mem::{self, MaybeUninit, align_of, size_of},
    pin::Pin,
    ptr,
    task::{Context, Poll},
};

/// An 8-byte-aligned byte buffer.
#[repr(C, align(8))]
struct AlignedBytes<const N: usize>([MaybeUninit<u8>; N]);

/// An owned, type-erased value that stays inline when it fits.
///
/// Values larger than 32 bytes, or with alignment above 16, fall back to a
/// boxed allocation.
pub struct InlineAny {
    inner: Inner,
}

const ANY_INLINE: usize = 32;

enum Inner {
    Inline {
        type_id: TypeId,
        drop: Option<unsafe fn(*mut u8)>,
        data: AlignedBytes<ANY_INLINE>,
    },
    Heap(Box<dyn Any + Send>),
    Taken,
}

// SAFETY: inline values are only stored through `new`, which requires
// `T: Send`; the heap variant is `Box<dyn Any + Send>`.
unsafe impl Send for InlineAny {}

unsafe fn drop_inline<T>(ptr: *mut u8) {
    unsafe { ptr::drop_in_place(ptr.cast::<T>()) };
}

impl InlineAny {
    /// Erases `value`, storing it inline when it fits.
    #[inline(always)]
    pub fn new<T: Any + Send>(value: T) -> Self {
        if size_of::<T>() <= ANY_INLINE && align_of::<T>() <= 8 {
            let mut data = AlignedBytes([MaybeUninit::uninit(); ANY_INLINE]);
            // SAFETY: the buffer is large enough and sufficiently aligned.
            unsafe { ptr::write(data.0.as_mut_ptr().cast::<T>(), value) };
            Self {
                inner: Inner::Inline {
                    type_id: TypeId::of::<T>(),
                    drop: Some(drop_inline::<T>),
                    data,
                },
            }
        } else {
            Self {
                inner: Inner::Heap(Box::new(value)),
            }
        }
    }

    /// Wraps a value that is already boxed.
    pub fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self {
            inner: Inner::Heap(value),
        }
    }

    /// The concrete type of the value.
    #[inline(always)]
    pub fn type_id(&self) -> TypeId {
        match &self.inner {
            Inner::Inline { type_id, .. } => *type_id,
            Inner::Heap(value) => value.as_ref().type_id(),
            Inner::Taken => TypeId::of::<()>(),
        }
    }

    /// Whether the value is of type `T`.
    #[inline(always)]
    pub fn is<T: Any>(&self) -> bool {
        self.type_id() == TypeId::of::<T>()
    }

    /// Borrows the value as `T`.
    #[inline(always)]
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        if !self.is::<T>() {
            return None;
        }
        match &self.inner {
            // SAFETY: the type id matched and the value lives in the buffer.
            Inner::Inline {
                data,
                drop: Some(_),
                ..
            } => Some(unsafe { &*data.0.as_ptr().cast::<T>() }),
            Inner::Heap(value) => value.downcast_ref::<T>(),
            Inner::Inline { drop: None, .. } | Inner::Taken => None,
        }
    }

    /// Takes the value out as `T`, leaving the container empty.
    #[inline(always)]
    pub fn take<T: Any>(&mut self) -> Option<T> {
        if let Inner::Inline {
            type_id,
            data,
            drop,
            ..
        } = &mut self.inner
        {
            if drop.is_none() || *type_id != TypeId::of::<T>() {
                return None;
            }
            // SAFETY: the type id matches and the value hasn't been taken.
            let value = unsafe { ptr::read(data.0.as_ptr().cast::<T>()) };
            *drop = None;
            return Some(value);
        }
        if !self.is::<T>() {
            return None;
        }
        let inner = mem::replace(&mut self.inner, Inner::Taken);
        match inner {
            Inner::Heap(value) => Some(
                *value
                    .downcast::<T>()
                    .unwrap_or_else(|_| unreachable!("type id matched")),
            ),
            _ => None,
        }
    }

    /// Takes the value out as `T`, returning it back when the type differs.
    #[inline(always)]
    pub fn downcast<T: Any>(self) -> Result<T, Self> {
        if !self.is::<T>() {
            return Err(self);
        }
        let this = mem::ManuallyDrop::new(self);
        // SAFETY: `this` is in `ManuallyDrop`, so the value is moved out
        // exactly once and the inline value is never dropped twice.
        match unsafe { ptr::addr_of!(this.inner).read() } {
            Inner::Inline { data, .. } => Ok(unsafe { ptr::read(data.0.as_ptr().cast::<T>()) }),
            Inner::Heap(value) => Ok(*value
                .downcast::<T>()
                .unwrap_or_else(|_| unreachable!("type id matched"))),
            Inner::Taken => unreachable!("an empty value has no type id match"),
        }
    }
}

impl std::fmt::Debug for InlineAny {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineAny").finish_non_exhaustive()
    }
}

impl Drop for InlineAny {
    #[inline]
    fn drop(&mut self) {
        if let Inner::Inline {
            data,
            drop: Some(drop),
            ..
        } = &mut self.inner
        {
            // SAFETY: the value is still in the buffer and not dropped yet.
            unsafe { (*drop)(data.0.as_mut_ptr().cast()) };
        }
    }
}

/// A future that stores small concrete futures inline instead of boxing them.
///
/// Futures that don't fit fall back to `Pin<Box<dyn Future>>`.
pub struct InlineFuture<T> {
    inner: FutureInner<T>,
    _pin: PhantomPinned,
}

const FUTURE_INLINE: usize = 40;

enum FutureInner<T> {
    Inline {
        data: AlignedBytes<FUTURE_INLINE>,
        poll: unsafe fn(Pin<&mut AlignedBytes<FUTURE_INLINE>>, &mut Context<'_>) -> Poll<T>,
        drop: unsafe fn(*mut u8),
    },
    Heap(Pin<Box<dyn Future<Output = T> + Send + 'static>>),
}

// SAFETY: `new` only stores `Send` futures, and the heap variant is a
// boxed `Send` future.
unsafe impl<T: Send> Send for InlineFuture<T> {}

unsafe fn poll_inline<F, T>(
    data: Pin<&mut AlignedBytes<FUTURE_INLINE>>,
    cx: &mut Context<'_>,
) -> Poll<T>
where
    F: Future<Output = T>,
{
    // SAFETY: the future was written into this buffer and the outer
    // `InlineFuture` is pinned, so its address hasn't moved.
    let fut =
        unsafe { Pin::new_unchecked(&mut *data.get_unchecked_mut().0.as_mut_ptr().cast::<F>()) };
    fut.poll(cx)
}

impl<T: 'static + Send> InlineFuture<T> {
    /// Wraps `future`, storing it inline when it fits.
    #[inline]
    pub fn new<F>(future: F) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        if size_of::<F>() <= FUTURE_INLINE && align_of::<F>() <= 8 {
            let mut data = AlignedBytes([MaybeUninit::uninit(); FUTURE_INLINE]);
            // SAFETY: the buffer is large enough and sufficiently aligned.
            unsafe { ptr::write(data.0.as_mut_ptr().cast::<F>(), future) };
            Self {
                inner: FutureInner::Inline {
                    data,
                    poll: poll_inline::<F, T>,
                    drop: drop_inline::<F>,
                },
                _pin: PhantomPinned,
            }
        } else {
            Self {
                inner: FutureInner::Heap(Box::pin(future)),
                _pin: PhantomPinned,
            }
        }
    }

    /// Boxes this future, for APIs that require a boxed future.
    #[inline(always)]
    pub fn into_boxed(self) -> Pin<Box<dyn Future<Output = T> + Send + 'static>> {
        let this = mem::ManuallyDrop::new(self);
        // SAFETY: `this` is forgotten, so the inner future is moved out once.
        let inner = unsafe { ptr::addr_of!(this.inner).read() };
        match inner {
            FutureInner::Heap(future) => future,
            inline @ FutureInner::Inline { .. } => Box::pin(Self {
                inner: inline,
                _pin: PhantomPinned,
            }),
        }
    }
}

impl<T> Future for InlineFuture<T> {
    type Output = T;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        // SAFETY: the outer future is pinned, so its inner field is too.
        let this = unsafe { self.get_unchecked_mut() };
        match &mut this.inner {
            FutureInner::Heap(future) => future.as_mut().poll(cx),
            FutureInner::Inline { data, poll, .. } => {
                // SAFETY: the buffer is pinned with the outer future.
                let data = unsafe { Pin::new_unchecked(data) };
                // SAFETY: `poll` matches the future stored in `data`.
                unsafe { (*poll)(data, cx) }
            }
        }
    }
}

/// A small stack array that doesn't initialize unused slots.
pub struct InlineArray<T, const N: usize> {
    data: [MaybeUninit<T>; N],
    len: usize,
}

impl<T, const N: usize> InlineArray<T, N> {
    /// An empty array.
    #[inline]
    pub fn new() -> Self {
        Self {
            data: [const { MaybeUninit::uninit() }; N],
            len: 0,
        }
    }

    /// Appends `value`, returning it back when the array is full.
    #[inline]
    pub fn push(&mut self, value: T) -> Result<(), T> {
        if self.len == N {
            return Err(value);
        }
        self.data[self.len].write(value);
        self.len += 1;
        Ok(())
    }

    /// The initialized values.
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: the first `len` slots were initialized.
        unsafe { std::slice::from_raw_parts(self.data.as_ptr().cast(), self.len) }
    }

    /// The initialized values, mutably.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: the first `len` slots were initialized.
        unsafe { std::slice::from_raw_parts_mut(self.data.as_mut_ptr().cast(), self.len) }
    }

    /// Takes all values out as a vector, leaving the array empty.
    #[inline]
    pub fn take(&mut self) -> Vec<T> {
        let mut out = Vec::with_capacity(self.len);
        for slot in &mut self.data[..self.len] {
            // SAFETY: the slot is initialized and taken once.
            out.push(unsafe { slot.assume_init_read() });
        }
        self.len = 0;
        out
    }
}

impl<T, const N: usize> Default for InlineArray<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Drop for InlineArray<T, N> {
    fn drop(&mut self) {
        for slot in &mut self.data[..self.len] {
            // SAFETY: the slot is initialized and dropped once.
            unsafe { slot.assume_init_drop() };
        }
    }
}

impl<T, const N: usize> std::fmt::Debug for InlineArray<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineArray")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Maps a future's output with one closure, projecting the inner future pin
/// without requiring it to be `Unpin`.
pub struct Map<F, C> {
    future: F,
    closure: Option<C>,
    _pin: PhantomPinned,
}

/// Wraps `future` so `closure` runs on its output.
#[inline]
pub fn map<F, C>(future: F, closure: C) -> Map<F, C> {
    Map {
        future,
        closure: Some(closure),
        _pin: PhantomPinned,
    }
}

impl<F, C, R> Future for Map<F, C>
where
    F: Future,
    C: FnOnce(F::Output) -> R,
{
    type Output = R;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<R> {
        // SAFETY: the outer `Map` is pinned, so its fields stay put.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: the future field is pinned with the outer future.
        let future = unsafe { Pin::new_unchecked(&mut this.future) };
        match future.poll(cx) {
            Poll::Ready(output) => {
                let closure = this
                    .closure
                    .take()
                    .expect("polled a Map future after it completed");
                Poll::Ready(closure(output))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<F, C> std::fmt::Debug for Map<F, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Map").finish_non_exhaustive()
    }
}

impl<T> std::fmt::Debug for InlineFuture<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineFuture").finish_non_exhaustive()
    }
}

impl<T> Drop for InlineFuture<T> {
    #[inline]
    fn drop(&mut self) {
        if let FutureInner::Inline { data, drop, .. } = &mut self.inner {
            // SAFETY: the future is still in the buffer and not dropped yet.
            unsafe { (*drop)(data.0.as_mut_ptr().cast()) };
        }
    }
}
