use crate::frontend::SchemeError;
use crate::runtime::VM;
use crate::value::heap_objects::{ControlPrimitiveKind, NativeArity, UserData};

use super::value::{FromSchemeVal, IntoSchemeResult};

/// Ergonomic typed Rust function registration trait (supporting 0..=8 typed arguments
/// and both infallible `IntoSchemeVal` and fallible `Result<T, E>` return types).
pub trait RegisterFn<Marker> {
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>);
}

/// Ergonomic typed method registration trait on custom `UserData` types (0..=4 extra args).
pub trait RegisterMethod<T: UserData, Marker> {
    fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>);
}

macro_rules! impl_register_fn {
    ($arity:expr; $($idx:tt : $T:ident),*) => {
        impl<F, R $(, $T)*> RegisterFn<($($T,)* R,)> for F
        where
            F: Fn($($T),*) -> R + Send + Sync + 'static,
            R: IntoSchemeResult + 'static,
            $($T: FromSchemeVal + 'static,)*
        {
            fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
                vm.register_native(
                    name,
                    NativeArity::Exact($arity),
                    ControlPrimitiveKind::None,
                    docstring,
                    move |vm, raw_args| {
                        let _ = raw_args;
                        let out = self($(
                            $T::from_vm_val(vm, raw_args[$idx])?
                        ),*);
                        out.into_vm_result(vm)
                    },
                );
            }
        }
    };
}

impl_register_fn!(0; );
impl_register_fn!(1; 0: A);
impl_register_fn!(2; 0: A, 1: B);
impl_register_fn!(3; 0: A, 1: B, 2: C);
impl_register_fn!(4; 0: A, 1: B, 2: C, 3: D);
impl_register_fn!(5; 0: A, 1: B, 2: C, 3: D, 4: E);
impl_register_fn!(6; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G);
impl_register_fn!(7; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H);
impl_register_fn!(8; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H, 7: I);
impl_register_fn!(9; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H, 7: I, 8: J);
impl_register_fn!(10; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H, 7: I, 8: J, 9: K);
impl_register_fn!(11; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H, 7: I, 8: J, 9: K, 10: L);
impl_register_fn!(12; 0: A, 1: B, 2: C, 3: D, 4: E, 5: G, 6: H, 7: I, 8: J, 9: K, 10: L, 11: M);

macro_rules! impl_register_method {
    ($total_arity:expr; $($idx:tt : $A:ident),*) => {
        impl<T, F, R $(, $A)*> RegisterMethod<T, ($($A,)* R,)> for F
        where
            T: UserData,
            F: Fn(&T $(, $A)*) -> R + Send + Sync + 'static,
            R: IntoSchemeResult + 'static,
            $($A: FromSchemeVal + 'static,)*
        {
            fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
                let method_name = name.to_string();
                vm.register_native(
                    name,
                    NativeArity::Exact($total_arity),
                    ControlPrimitiveKind::None,
                    docstring,
                    move |vm, raw_args| {
                        let custom = vm
                            .heap
                            .as_custom(raw_args[0])
                            .cloned()
                            .ok_or_else(|| {
                                SchemeError::type_err(
                                    T::type_name(),
                                    vm.type_name(raw_args[0]),
                                    Some(method_name.clone()),
                                    vm.current_span(),
                                )
                            })?;
                        let Some(target) = custom.downcast_ref::<T>() else {
                            return Err(SchemeError::type_err(
                                T::type_name(),
                                vm.type_name(raw_args[0]),
                                Some(method_name.clone()),
                                vm.current_span(),
                            ));
                        };
                        let out = self(
                            target
                            $(, $A::from_vm_val(vm, raw_args[$idx])?)*
                        );
                        out.into_vm_result(vm)
                    },
                );
            }
        }
    };
}

impl_register_method!(1; );
impl_register_method!(2; 1: A);
impl_register_method!(3; 1: A, 2: B);
impl_register_method!(4; 1: A, 2: B, 3: C);
impl_register_method!(5; 1: A, 2: B, 3: C, 4: D);

// --- Zero-copy `&str` borrowed argument markers for hot editor FFI ---

#[doc(hidden)]
pub struct StrRef;

impl<F, R> RegisterFn<(StrRef, R)> for F
where
    F: Fn(&str) -> R + Send + Sync + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let fn_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let out = {
                    let s = vm.expect_str(raw_args[0], &fn_name)?;
                    self(s)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<F, R> RegisterFn<(StrRef, StrRef, R)> for F
where
    F: Fn(&str, &str) -> R + Send + Sync + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let fn_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let out = {
                    let a = vm.expect_str(raw_args[0], &fn_name)?;
                    let b = vm.expect_str(raw_args[1], &fn_name)?;
                    self(a, b)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<F, B, R> RegisterFn<(StrRef, B, R)> for F
where
    F: Fn(&str, B) -> R + Send + Sync + 'static,
    B: FromSchemeVal + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let fn_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let b = B::from_vm_val(vm, raw_args[1])?;
                let out = {
                    let a = vm.expect_str(raw_args[0], &fn_name)?;
                    self(a, b)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<F, A, R> RegisterFn<(A, StrRef, R)> for F
where
    F: Fn(A, &str) -> R + Send + Sync + 'static,
    A: FromSchemeVal + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let fn_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let a = A::from_vm_val(vm, raw_args[0])?;
                let out = {
                    let b = vm.expect_str(raw_args[1], &fn_name)?;
                    self(a, b)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<F, R> RegisterFn<(StrRef, StrRef, StrRef, R)> for F
where
    F: Fn(&str, &str, &str) -> R + Send + Sync + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let fn_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(3),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let out = {
                    let a = vm.expect_str(raw_args[0], &fn_name)?;
                    let b = vm.expect_str(raw_args[1], &fn_name)?;
                    let c = vm.expect_str(raw_args[2], &fn_name)?;
                    self(a, b, c)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<T, F, R> RegisterMethod<T, (StrRef, R)> for F
where
    T: UserData,
    F: Fn(&T, &str) -> R + Send + Sync + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let method_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let custom = vm.heap.as_custom(raw_args[0]).cloned().ok_or_else(|| {
                    SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    )
                })?;
                let Some(target) = custom.downcast_ref::<T>() else {
                    return Err(SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    ));
                };
                let out = {
                    let s = vm.expect_str(raw_args[1], &method_name)?;
                    self(target, s)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<T, F, R> RegisterMethod<T, (StrRef, StrRef, R)> for F
where
    T: UserData,
    F: Fn(&T, &str, &str) -> R + Send + Sync + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let method_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(3),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let custom = vm.heap.as_custom(raw_args[0]).cloned().ok_or_else(|| {
                    SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    )
                })?;
                let Some(target) = custom.downcast_ref::<T>() else {
                    return Err(SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    ));
                };
                let out = {
                    let a = vm.expect_str(raw_args[1], &method_name)?;
                    let b = vm.expect_str(raw_args[2], &method_name)?;
                    self(target, a, b)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<T, F, A, R> RegisterMethod<T, (A, StrRef, R)> for F
where
    T: UserData,
    F: Fn(&T, A, &str) -> R + Send + Sync + 'static,
    A: FromSchemeVal + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let method_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(3),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let custom = vm.heap.as_custom(raw_args[0]).cloned().ok_or_else(|| {
                    SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    )
                })?;
                let Some(target) = custom.downcast_ref::<T>() else {
                    return Err(SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    ));
                };
                let a = A::from_vm_val(vm, raw_args[1])?;
                let out = {
                    let s = vm.expect_str(raw_args[2], &method_name)?;
                    self(target, a, s)
                };
                out.into_vm_result(vm)
            },
        );
    }
}

impl<T, F, B, R> RegisterMethod<T, (StrRef, B, R)> for F
where
    T: UserData,
    F: Fn(&T, &str, B) -> R + Send + Sync + 'static,
    B: FromSchemeVal + 'static,
    R: IntoSchemeResult + 'static,
{
    fn register_method_into(self, vm: &mut VM, name: &str, docstring: Option<&str>) {
        let method_name = name.to_string();
        vm.register_native(
            name,
            NativeArity::Exact(3),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let custom = vm.heap.as_custom(raw_args[0]).cloned().ok_or_else(|| {
                    SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    )
                })?;
                let Some(target) = custom.downcast_ref::<T>() else {
                    return Err(SchemeError::type_err(
                        T::type_name(),
                        vm.type_name(raw_args[0]),
                        Some(method_name.clone()),
                        vm.current_span(),
                    ));
                };
                let b = B::from_vm_val(vm, raw_args[2])?;
                let out = {
                    let s = vm.expect_str(raw_args[1], &method_name)?;
                    self(target, s, b)
                };
                out.into_vm_result(vm)
            },
        );
    }
}
