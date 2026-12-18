//! Tuple implementations for the response sets.
//!
//! Every tuple of up to 16 [`Declare`]s is a [`ResponseSet`], and a
//! [`DecodeResponses`] when each declaration can be decoded. Position `N`
//! of the tuple [`Contains`] its declaration's handed-over value at
//! [`At<N>`], with a single impl per position. Two-element sets store the
//! value inline in a [`TupleResponse`]; larger ones use the erased default
//! `store`.

use http::{HeaderMap, StatusCode};

use crate::{
    body::Body,
    client::decode::DecodeDeclaration,
    meta::ResponseMeta,
    response::Declare,
    union::{
        At, Contains, DecodeOutput, DecodeResponses, Merge, ResponseSet, ResponseStorage,
        TupleResponse,
    },
};

macro_rules! tuples {
    ($(($($name:ident $index:tt),+);)+) => {$(
        impl<$($name: Declare),+> ResponseSet for ($($name,)+) {
            const EMPTY: Self = ($($name::EMPTY,)+);

            fn metas(&self) -> Vec<ResponseMeta> {
                vec![$(self.$index.meta()),+]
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

        impl<$($name: Declare + DecodeDeclaration + Send + Sync),+> DecodeResponses for ($($name,)+) {
            async fn decode(&self, status: StatusCode, headers: &HeaderMap, body: Body) -> DecodeOutput {
                $(
                    if self.$index.meta().status() == status {
                        return (Some(self.$index.decode(headers, body).await), Body::empty());
                    }
                )+
                (None, body)
            }
        }
    )+};
}

// Position `N` of an `n`-tuple, for every `n` other than 2.
macro_rules! contains {
    ($([$($all:ident)+] $name:ident $index:tt;)+) => {$(
        #[diagnostic::do_not_recommend]
        impl<T, $($all),+> Contains<T, At<$index>> for ($($all,)+)
        where
            $name: Declare<Handed = T>,
            Self: ResponseStorage,
        {
        }
    )+};
}

tuples! {
    (A0 0);
    (A0 0, A1 1);
    (A0 0, A1 1, A2 2);
    (A0 0, A1 1, A2 2, A3 3);
    (A0 0, A1 1, A2 2, A3 3, A4 4);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13, A14 14);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13, A14 14, A15 15);
}

contains! {
    [A0] A0 0;
    [A0 A1 A2] A0 0;
    [A0 A1 A2] A1 1;
    [A0 A1 A2] A2 2;
    [A0 A1 A2 A3] A0 0;
    [A0 A1 A2 A3] A1 1;
    [A0 A1 A2 A3] A2 2;
    [A0 A1 A2 A3] A3 3;
    [A0 A1 A2 A3 A4] A0 0;
    [A0 A1 A2 A3 A4] A1 1;
    [A0 A1 A2 A3 A4] A2 2;
    [A0 A1 A2 A3 A4] A3 3;
    [A0 A1 A2 A3 A4] A4 4;
    [A0 A1 A2 A3 A4 A5] A0 0;
    [A0 A1 A2 A3 A4 A5] A1 1;
    [A0 A1 A2 A3 A4 A5] A2 2;
    [A0 A1 A2 A3 A4 A5] A3 3;
    [A0 A1 A2 A3 A4 A5] A4 4;
    [A0 A1 A2 A3 A4 A5] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A0 0;
    [A0 A1 A2 A3 A4 A5 A6] A1 1;
    [A0 A1 A2 A3 A4 A5 A6] A2 2;
    [A0 A1 A2 A3 A4 A5 A6] A3 3;
    [A0 A1 A2 A3 A4 A5 A6] A4 4;
    [A0 A1 A2 A3 A4 A5 A6] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A15 15;
}

#[diagnostic::do_not_recommend]
impl<T, A0, A1> Contains<T, At<0>> for (A0, A1)
where
    A0: Declare<Handed = T>,
    A1: Declare,
    T: Send + 'static,
{
    fn store(value: T) -> <Self as ResponseStorage>::Storage {
        TupleResponse::<T, A1::Handed>::V0(Some(value))
    }
}

#[diagnostic::do_not_recommend]
impl<T, A0, A1> Contains<T, At<1>> for (A0, A1)
where
    A0: Declare,
    A1: Declare<Handed = T>,
    T: Send + 'static,
{
    fn store(value: T) -> <Self as ResponseStorage>::Storage {
        TupleResponse::<A0::Handed, T>::V1(Some(value))
    }
}
