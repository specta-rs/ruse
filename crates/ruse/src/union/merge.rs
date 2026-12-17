//! The union of two response sets.

use std::any::Any;

use http::{HeaderMap, StatusCode};

use crate::{
    body::Body,
    client::decode::DecodeBodyless,
    meta::ResponseMeta,
    union::{Contains, DecodeOutput, DecodeResponses, Left, ResponseSet, Right},
};

/// The declarations of `A` followed by those of `B`.
///
/// An endpoint's errors and its middleware's errors are kept as separate
/// sets and merged, so neither has to be flattened into one tuple. A value
/// is declared when either side declares it ([`Left`] or [`Right`] in the
/// [`Contains`] index). The metadata, client decoding and `OpenAPI` see
/// `A`'s declarations, then `B`'s.
///
/// [`ReplyOf`](crate::ReplyOf) uses it for an endpoint with middleware, so a
/// handler can return a middleware's error too. Users rarely name it.
///
/// ```
/// use ruse::{Errors, Merge, errors, response};
///
/// type EndpointErrors = response::Of<errors::NotFound>;
/// type MiddlewareErrors = response::Of<errors::Unauthorized>;
///
/// // Either side's value is accepted.
/// let error: Errors<Merge<EndpointErrors, MiddlewareErrors>> = Errors::new(errors::Unauthorized);
/// assert!(error.is::<errors::Unauthorized, _>());
/// assert!(!error.is::<errors::NotFound, _>());
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Merge<A, B>(
    /// The first set's declarations.
    pub A,
    /// The second set's declarations.
    pub B,
);

impl<A: ResponseSet, B: ResponseSet> ResponseSet for Merge<A, B> {
    const EMPTY: Self = Self(A::EMPTY, B::EMPTY);

    fn metas(&self) -> Vec<ResponseMeta> {
        let mut metas = self.0.metas();
        metas.extend(self.1.metas());
        metas
    }

    type WithRight<Rest: ResponseSet> = Merge<Self, Rest>;

    fn append<Rest: ResponseSet>(self, rest: Rest) -> Self::WithRight<Rest> {
        Merge(self, rest)
    }

    type Joined<Left: ResponseSet> = <Left as ResponseSet>::WithRight<Self>;

    fn joined_with<Left: ResponseSet>(self, left: Left) -> Self::Joined<Left> {
        left.append(self)
    }
}

#[diagnostic::do_not_recommend]
impl<T, A: Contains<T, I>, B, I> Contains<T, Left<I>> for Merge<A, B> {}

#[diagnostic::do_not_recommend]
impl<T, A, B: Contains<T, I>, I> Contains<T, Right<I>> for Merge<A, B> {}

impl<A, B> DecodeResponses for Merge<A, B>
where
    A: DecodeResponses + Sync,
    B: DecodeResponses + Sync,
{
    async fn decode(&self, status: StatusCode, headers: &HeaderMap, body: Body) -> DecodeOutput {
        match self.0.decode(status, headers, body).await {
            (Some(decoded), body) => (Some(decoded), body),
            (None, body) => self.1.decode(status, headers, body).await,
        }
    }
}

impl<A: DecodeBodyless, B: DecodeBodyless> DecodeBodyless for Merge<A, B> {
    fn decode_bodyless(
        &self,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Result<Box<dyn Any + Send>, String>> {
        self.0
            .decode_bodyless(status, headers)
            .or_else(|| self.1.decode_bodyless(status, headers))
    }
}
