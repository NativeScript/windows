use metadata::declarations::base_class_declaration::BaseClassDeclarationImpl;
use metadata::declarations::class_declaration::ClassDeclaration;
use metadata::declarations::declaration::Declaration;
use metadata::declarations::event_declaration::EventDeclaration;
use metadata::declarations::method_declaration::MethodDeclaration;
use metadata::declarations::property_declaration::PropertyDeclaration;
use metadata::meta_data_reader::MetadataReader;
use std::collections::HashSet;

#[cfg(feature = "classic")]
pub(crate) fn split_type_name(type_name: &str) -> (Option<String>, String) {
    match type_name.rsplit_once('.') {
        Some((namespace, class_name)) => (Some(namespace.to_string()), class_name.to_string()),
        None => (None, type_name.to_string()),
    }
}

pub(crate) fn extend_class_methods(
    class_declaration: &ClassDeclaration,
    methods: &mut Vec<MethodDeclaration>,
    seen: &mut HashSet<String>,
) {
    for method in class_declaration.methods() {
        let mut method_name = method.overload_name().to_string();
        if method_name.is_empty() {
            method_name = method.name().to_string();
        }
        if seen.insert(method_name) {
            methods.push(method.clone());
        }
    }

    if let Some(default_interface) = class_declaration.default_interface() {
        for method in default_interface.methods() {
            let mut method_name = method.overload_name().to_string();
            if method_name.is_empty() {
                method_name = method.name().to_string();
            }
            if seen.insert(method_name) {
                methods.push(method.clone());
            }
        }
    }

    for interface in class_declaration.implemented_interfaces() {
        for method in interface.methods() {
            let mut method_name = method.overload_name().to_string();
            if method_name.is_empty() {
                method_name = method.name().to_string();
            }
            if seen.insert(method_name) {
                methods.push(method.clone());
            }
        }
    }

    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                extend_class_methods(base_class, methods, seen);
            }
        }
    }
}

/// Like `extend_class_methods`, but keeps every overload under its public name instead of only
/// the first-seen one. The callers that build actually-callable closures (`ns_hostobject`'s host
/// ctor/prototype) need every arity so they can pick the one matching the call's argument count;
/// `extend_class_methods`'s one-per-name view is only correct for enumeration (member listing).
pub(crate) fn extend_class_methods_grouped(
    class_declaration: &ClassDeclaration,
    out: &mut std::collections::HashMap<String, Vec<MethodDeclaration>>,
) {
    // Same method can legitimately appear in both `methods()` and `default_interface()`/an
    // implemented interface (WinRT class methods are usually declared via their interface); a
    // per-name+arity dedup keeps those from producing duplicate candidates without dropping
    // genuinely distinct overloads that happen to share an arity across interfaces (rare, but
    // arity is the only signal callers select on, so name+arity is the right dedup key here).
    let mut push = |key: &str, m: &MethodDeclaration| {
        let bucket = out.entry(key.to_string()).or_default();
        if !bucket.iter().any(|existing: &MethodDeclaration| {
            existing.number_of_parameters() == m.number_of_parameters()
        }) {
            bucket.push(m.clone());
        }
    };
    let mut all: Vec<&MethodDeclaration> = class_declaration.methods().iter().collect();
    if let Some(default_interface) = class_declaration.default_interface() {
        all.extend(default_interface.methods().iter());
    }
    for interface in class_declaration.implemented_interfaces() {
        all.extend(interface.methods().iter());
    }
    // Same-interface overloads carry an `[Overload]` metadata name (`CreateColorBrush(Color)` is
    // `CreateColorBrushWithColor`); that name stays callable as-is. The public name must also
    // reach every overload, or `CreateColorBrush(color)` resolves to the 0-arg method and the
    // argument is silently dropped. Second pass, so a default overload wins an arity tie.
    for m in &all {
        let on = m.overload_name();
        push(if on.is_empty() { m.name() } else { on }, m);
    }
    for m in &all {
        let on = m.overload_name();
        if !on.is_empty() && on != m.name() {
            push(m.name(), m);
        }
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                extend_class_methods_grouped(base_class, out);
            }
        }
    }
}

pub(crate) fn extend_class_properties(
    class_declaration: &ClassDeclaration,
    properties: &mut Vec<PropertyDeclaration>,
    seen: &mut HashSet<String>,
) {
    for property in class_declaration.properties() {
        if seen.insert(property.name().to_string()) {
            properties.push(property.clone());
        }
    }

    if let Some(default_interface) = class_declaration.default_interface() {
        for property in default_interface.properties() {
            if seen.insert(property.name().to_string()) {
                properties.push(property.clone());
            }
        }
    }

    for interface in class_declaration.implemented_interfaces() {
        for property in interface.properties() {
            if seen.insert(property.name().to_string()) {
                properties.push(property.clone());
            }
        }
    }

    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                extend_class_properties(base_class, properties, seen);
            }
        }
    }
}

pub(crate) fn collect_class_methods(
    class_declaration: &ClassDeclaration,
) -> Vec<MethodDeclaration> {
    let mut methods = Vec::new();
    let mut seen = HashSet::new();
    extend_class_methods(class_declaration, &mut methods, &mut seen);
    methods
}

pub(crate) fn collect_class_properties(
    class_declaration: &ClassDeclaration,
) -> Vec<PropertyDeclaration> {
    let mut properties = Vec::new();
    let mut seen = HashSet::new();
    extend_class_properties(class_declaration, &mut properties, &mut seen);
    properties
}

/// Look up a property by name across the class, its default interface,
/// implemented interfaces, and base-class chain — returning as soon as one
/// matches. Used on every property write, so it skips the `Vec` allocation
/// and full hierarchy walk that `collect_class_properties` does.
#[cfg_attr(not(feature = "napi_engine"), allow(dead_code))]
pub(crate) fn find_class_property(
    class_declaration: &ClassDeclaration,
    name: &str,
) -> Option<PropertyDeclaration> {
    if let Some(p) = class_declaration
        .properties()
        .iter()
        .find(|p| p.name() == name)
    {
        return Some(p.clone());
    }
    if let Some(di) = class_declaration.default_interface() {
        if let Some(p) = di.properties().iter().find(|p| p.name() == name) {
            return Some(p.clone());
        }
    }
    for iface in class_declaration.implemented_interfaces() {
        if let Some(p) = iface.properties().iter().find(|p| p.name() == name) {
            return Some(p.clone());
        }
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                return find_class_property(base_class, name);
            }
        }
    }
    None
}

/// Look up a method by name. Matches the overload name when present, falling
/// back to the plain name. Walks the class hierarchy and returns the first
/// match. Same hot-path benefit as `find_class_property`.
#[cfg_attr(not(feature = "napi_engine"), allow(dead_code))]
pub(crate) fn find_class_method(
    class_declaration: &ClassDeclaration,
    name: &str,
) -> Option<MethodDeclaration> {
    let matches = |m: &MethodDeclaration| {
        let on = m.overload_name();
        (!on.is_empty() && on == name) || m.name() == name
    };
    if let Some(m) = class_declaration.methods().iter().find(|m| matches(m)) {
        return Some(m.clone());
    }
    if let Some(di) = class_declaration.default_interface() {
        if let Some(m) = di.methods().iter().find(|m| matches(m)) {
            return Some(m.clone());
        }
    }
    for iface in class_declaration.implemented_interfaces() {
        if let Some(m) = iface.methods().iter().find(|m| matches(m)) {
            return Some(m.clone());
        }
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                return find_class_method(base_class, name);
            }
        }
    }
    None
}

/// Collect every method named `name` (matching the overload name when present, else the plain
/// name) across the class's own methods, default interface, implemented interfaces, and base
/// class chain. Unlike `find_class_method`, does not stop at the first match: WinRT overloads
/// sharing one public name (e.g. `Launcher.LaunchUriAsync(uri)` / `(uri, options)` /
/// `(uri, options, data)`) are each a distinct ABI method on a distinct interface, so a caller
/// needs every candidate to pick the one matching the arguments actually supplied.
pub(crate) fn find_class_methods(
    class_declaration: &ClassDeclaration,
    name: &str,
) -> Vec<MethodDeclaration> {
    let matches = |m: &MethodDeclaration| {
        let on = m.overload_name();
        (!on.is_empty() && on == name) || m.name() == name
    };
    let mut out: Vec<MethodDeclaration> = Vec::new();
    out.extend(
        class_declaration
            .methods()
            .iter()
            .filter(|m| matches(m))
            .cloned(),
    );
    if let Some(di) = class_declaration.default_interface() {
        out.extend(di.methods().iter().filter(|m| matches(m)).cloned());
    }
    for iface in class_declaration.implemented_interfaces() {
        out.extend(iface.methods().iter().filter(|m| matches(m)).cloned());
    }
    if !out.is_empty() {
        return out;
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_declaration) =
            MetadataReader::find_by_name(class_declaration.base_full_name())
        {
            let base_lock = base_declaration.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                return find_class_methods(base_class, name);
            }
        }
    }
    out
}

/// Pick the overload matching the supplied argument count from every method named `name`.
/// Falls back to the first name match when no candidate's arity matches exactly (e.g. the
/// metadata-reported arity is off, or `name` isn't a method at all) so callers can still surface
/// a normal WinRT-call error instead of silently doing nothing.
#[cfg(feature = "classic")]
pub(crate) fn find_class_method_by_arity(
    class_declaration: &ClassDeclaration,
    name: &str,
    argc: usize,
) -> Option<MethodDeclaration> {
    let candidates = find_class_methods(class_declaration, name);
    candidates
        .iter()
        .find(|m| m.number_of_parameters() == argc)
        .or_else(|| candidates.first())
        .cloned()
}

thread_local! {
    // Bound method (metadata scope, token) → every overload sharing its public name. See
    // `register_overload_siblings`. `None` records a method with no siblings, so the class scan
    // runs once per method either way.
    static OVERLOAD_SIBLINGS: std::cell::RefCell<ahash::AHashMap<(usize, i32), Option<std::rc::Rc<Siblings>>>> =
        std::cell::RefCell::new(ahash::AHashMap::new());
}

/// A bound method's overloads, the bound one first, with their arities worked out once.
pub(crate) struct Siblings {
    methods: Vec<MethodDeclaration>,
    /// Per method: its parameter count, and its in-parameter count (a call may leave trailing
    /// out parameters out).
    arities: Vec<(usize, usize)>,
}

impl Siblings {
    fn arity_matches(&self, i: usize, argc: usize) -> bool {
        let (all, inputs) = self.arities[i];
        argc == all || argc == inputs
    }

    pub(crate) fn methods(&self) -> &[MethodDeclaration] {
        &self.methods
    }

    /// How many of the overloads a call with `argc` arguments could mean: past one, the call
    /// picks by argument type.
    pub(crate) fn matching(&self, argc: usize) -> usize {
        (0..self.methods.len()).filter(|&i| self.arity_matches(i, argc)).count()
    }
}

/// The overloads registered for `bound` (see `register_overload_siblings`), if it has any.
#[cfg(feature = "classic")]
pub(crate) fn overload_siblings(bound: &MethodDeclaration) -> Option<std::rc::Rc<Siblings>> {
    OVERLOAD_SIBLINGS.with(|m| m.borrow().get(&method_identity(bound)).cloned().flatten())
}

/// The overload a call resolved to, borrowed from its `Siblings` rather than cloned per call.
pub(crate) struct Overload(std::rc::Rc<Siblings>, usize);

impl std::ops::Deref for Overload {
    type Target = MethodDeclaration;

    fn deref(&self) -> &MethodDeclaration {
        &self.0.methods[self.1]
    }
}

#[cfg(feature = "classic")]
fn method_identity(m: &MethodDeclaration) -> (usize, i32) {
    use windows::core::Interface;
    (m.metadata().map(|md| md.as_raw() as usize).unwrap_or(0), m.token().0)
}

/// The classic engine binds one `MethodDeclaration` per JS function when a member is first read,
/// before any arguments exist. WinRT same-interface overloads carry distinct `[Overload]` names
/// (`CreateColorBrush(Color)` is `CreateColorBrushWithColor`), so a lookup of the public name binds
/// only one of them. Record the others so the call can switch to the one its arguments mean
/// (`overload_for_call`): by count, or by type when counts match (`AppWindow.SetPresenter` takes
/// an `AppWindowPresenter` or an `AppWindowPresenterKind`).
/// Only public-name lookups register; an `[Overload]`-name lookup stays bound to exactly that method.
#[cfg(feature = "classic")]
pub(crate) fn register_overload_siblings(
    class_declaration: &ClassDeclaration,
    js_name: &str,
    bound: &MethodDeclaration,
) {
    if bound.name() != js_name {
        return;
    }
    let key = method_identity(bound);
    if OVERLOAD_SIBLINGS.with(|m| m.borrow().contains_key(&key)) {
        return;
    }
    let candidates = find_class_methods(class_declaration, js_name);
    // (a method can be listed by the class and by its interface: the same parameters are one)
    let mut seen = vec![parameter_types(bound)];
    let mut siblings: Vec<&MethodDeclaration> = vec![bound];
    for m in &candidates {
        if m.name() == js_name && m.is_static() == bound.is_static() {
            let types = parameter_types(m);
            if !seen.contains(&types) {
                seen.push(types);
                siblings.push(m);
            }
        }
    }
    let entry = (siblings.len() > 1).then(|| {
        let arities = siblings
            .iter()
            .map(|m| (m.number_of_parameters(), m.parameters().iter().filter(|p| is_input_param(p)).count()))
            .collect();
        std::rc::Rc::new(Siblings { methods: siblings.into_iter().cloned().collect(), arities })
    });
    OVERLOAD_SIBLINGS.with(|m| m.borrow_mut().insert(key, entry));
}

#[cfg(feature = "classic")]
fn parameter_types(m: &MethodDeclaration) -> Vec<String> {
    m.parameters()
        .iter()
        .map(|p| {
            p.metadata()
                .map(|md| metadata::signature::Signature::to_string(md, &p.type_()))
                .unwrap_or_default()
        })
        .collect()
}

/// The overload of `bound` a call with `args` means, when it isn't `bound` itself (see
/// `register_overload_siblings`). `None` means call `bound` as-is.
#[cfg(feature = "classic")]
pub(crate) fn overload_for_call(
    bound: &MethodDeclaration,
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments,
) -> Option<Overload> {
    let argc = args.length() as usize;
    let siblings = overload_siblings(bound)?;
    if siblings.matching(argc) < 2 {
        // by count: `bound` (first) when its parameter count fits, else the sibling whose does
        if siblings.arities[0].0 == argc {
            return None;
        }
        let i = siblings.arities.iter().position(|&(all, _)| all == argc)?;
        return Some(Overload(siblings, i));
    }
    let i = pick_static_overload(&siblings.methods, scope, args);
    (method_identity(&siblings.methods[i]) != method_identity(bound)).then(|| Overload(siblings, i))
}

/// Whether `p` is an in parameter. Out parameters keep their argument position, but a call may
/// leave trailing ones out (they come back in the result).
fn is_input_param(p: &metadata::declarations::parameter_declaration::ParameterDeclaration) -> bool {
    !p.is_out()
        && !p.metadata().map_or(false, |md| {
            metadata::signature::Signature::to_string(md, &p.type_())
                .trim()
                .starts_with("ByRef ")
        })
}

fn arity_matches(m: &MethodDeclaration, argc: usize) -> bool {
    argc == m.number_of_parameters()
        || argc == m.parameters().iter().filter(|p| is_input_param(p)).count()
}

/// Field names of the struct a parameter takes, or None for any other type.
fn struct_param_fields(
    p: &metadata::declarations::parameter_declaration::ParameterDeclaration,
) -> Option<Vec<String>> {
    use metadata::declarations::declaration::DeclarationKind;
    use metadata::declarations::struct_declaration::StructDeclaration;
    let sig = metadata::signature::Signature::to_string(p.metadata()?, &p.type_());
    let sig = sig.trim();
    if !sig.contains('.') {
        return None;
    }
    let decl = MetadataReader::find_by_name(crate::helpers::strip_generic_suffix(sig))?;
    let lock = decl.read();
    if lock.kind() != DeclarationKind::Struct {
        return None;
    }
    let sd = lock.as_any().downcast_ref::<StructDeclaration>()?;
    Some(sd.fields().iter().map(|f| f.name().to_string()).collect())
}

/// What a call argument is, for telling apart overloads that take the same number of arguments.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ArgKind {
    Number,
    String,
    Boolean,
    Function,
    Object,
    Nullish,
    Other,
}

/// What a parameter takes, as far as `ArgKind` can tell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ParamKind {
    /// Integers, floats and enums (which signatures spell as `Int32`).
    Number,
    String,
    Boolean,
    /// A runtime class, interface or delegate.
    Reference,
    Struct,
    Array,
    /// Anything else: `Object`, `Guid`, `Char16`, generic instances (`IReference<T>` takes a
    /// primitive), type parameters, by-ref.
    Any,
}

fn param_kind(p: &metadata::declarations::parameter_declaration::ParameterDeclaration) -> ParamKind {
    match p.metadata() {
        Some(md) => param_kind_of(metadata::signature::Signature::to_string(md, &p.type_()).trim()),
        None => ParamKind::Any,
    }
}

fn param_kind_of(sig: &str) -> ParamKind {
    use metadata::declarations::declaration::DeclarationKind;
    match sig {
        "Boolean" => ParamKind::Boolean,
        "Int8" | "UInt8" | "Int16" | "UInt16" | "Int32" | "UInt32" | "Int64" | "UInt64" | "Single"
        | "Double" => ParamKind::Number,
        "String" => ParamKind::String,
        _ if sig.ends_with("[]") => ParamKind::Array,
        _ if sig.contains('<') || !sig.contains('.') || sig.starts_with("ByRef ") => ParamKind::Any,
        _ => match MetadataReader::find_by_name(sig).map(|d| d.read().kind()) {
            Some(DeclarationKind::Struct) => ParamKind::Struct,
            Some(DeclarationKind::Class | DeclarationKind::Interface | DeclarationKind::Delegate) => {
                ParamKind::Reference
            }
            _ => ParamKind::Any,
        },
    }
}

/// Whether an `arg` can be passed as a `param`: `None` when it can't, `Some(true)` when it is
/// exactly that kind. Only clear mismatches rule an overload out; conversions the call might
/// still make (a string for a `Uri`, a number for a `TimeSpan`) don't.
fn arg_fits(param: ParamKind, arg: ArgKind) -> Option<bool> {
    use ArgKind as A;
    use ParamKind as P;
    match (param, arg) {
        (P::Any, _) => Some(false),
        (P::Number, A::Number) | (P::Boolean, A::Boolean) | (P::String, A::String) => Some(true),
        (P::Number | P::Boolean, _) => None,
        (P::String, A::Nullish) => Some(false),
        (P::String, _) => None,
        (P::Reference, A::Object | A::Function | A::Nullish) => Some(true),
        (P::Reference, A::Number | A::Boolean) => None,
        (P::Struct | P::Array, A::Object) => Some(true),
        (P::Struct, A::Boolean | A::Function | A::Nullish) => None,
        (P::Array, A::Number | A::Boolean | A::String) => None,
        _ => Some(false),
    }
}

/// Index of the overload in `candidates` (methods sharing a public name) that a call with `argc`
/// arguments means. The argument count decides first. Overloads can share it, and then:
/// - arguments of a kind a parameter can't take rule an overload out (`AppWindow.SetPresenter`
///   takes an `AppWindowPresenter` or an `AppWindowPresenterKind`: a number is the kind);
/// - an object argument that has every field of a struct parameter, matching the most fields
///   (VisualTreeHelper.FindElementsInHostCoordinates takes a Point or a Rect);
/// - the most arguments of exactly the parameter's kind;
/// - [DefaultOverload]; then metadata order.
///
/// `has(j, name)` is whether argument `j` has property `name`, or None when it is not a plain
/// object (a buffer, a primitive); `kind(j)` is what argument `j` is.
pub(crate) fn pick_overload(
    candidates: &[MethodDeclaration],
    argc: usize,
    mut has: impl FnMut(usize, &str) -> Option<bool>,
    mut kind: impl FnMut(usize) -> ArgKind,
) -> usize {
    let same_arity: Vec<usize> = (0..candidates.len())
        .filter(|&i| arity_matches(&candidates[i], argc))
        .collect();
    match same_arity.len() {
        0 => {
            return candidates
                .iter()
                .position(|m| m.is_default_overload())
                .unwrap_or(0)
        }
        1 => return same_arity[0],
        _ => {}
    }
    let mut best: Option<(usize, (bool, bool, usize, usize, bool))> = None;
    for &i in &same_arity {
        let m = &candidates[i];
        let (mut typed, mut exact) = (true, 0usize);
        let (mut fits, mut fields) = (true, 0usize);
        for (j, p) in m.parameters().iter().enumerate() {
            if j >= argc || !is_input_param(p) {
                continue;
            }
            match arg_fits(param_kind(p), kind(j)) {
                None => typed = false,
                Some(true) => exact += 1,
                Some(false) => {}
            }
            let Some(names) = struct_param_fields(p).filter(|n| !n.is_empty()) else {
                continue;
            };
            if has(j, &names[0]).is_none() {
                continue;
            }
            if names.iter().all(|n| has(j, n) == Some(true)) {
                fields += names.len();
            } else {
                fits = false;
            }
        }
        let key = (typed, fits, fields, exact, m.is_default_overload());
        if best.as_ref().map_or(true, |(_, k)| key > *k) {
            best = Some((i, key));
        }
    }
    best.map_or(same_arity[0], |(i, _)| i)
}

/// [`pick_overload`] for a classic-engine call.
#[cfg(feature = "classic")]
pub(crate) fn pick_static_overload(
    candidates: &[MethodDeclaration],
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments,
) -> usize {
    pick_overload(
        candidates,
        args.length() as usize,
        |j, name| {
            let arg = args.get(j as i32);
            if !arg.is_object() || arg.is_array_buffer() || arg.is_array_buffer_view() {
                return None;
            }
            let obj = arg.to_object(scope)?;
            let key = v8::String::new(scope, name)?;
            obj.has(scope, key.into())
        },
        |j| {
            let arg = args.get(j as i32);
            if arg.is_null_or_undefined() {
                ArgKind::Nullish
            } else if arg.is_number() || arg.is_big_int() {
                ArgKind::Number
            } else if arg.is_string() {
                ArgKind::String
            } else if arg.is_boolean() {
                ArgKind::Boolean
            } else if arg.is_function() {
                ArgKind::Function
            } else if arg.is_object() {
                ArgKind::Object
            } else {
                ArgKind::Other
            }
        },
    )
}

pub(crate) fn class_method_matches(class_declaration: &ClassDeclaration, name: &str) -> bool {
    let method_match = |m: &MethodDeclaration| {
        let on = m.overload_name();
        (!on.is_empty() && on == name) || m.name() == name
    };

    if class_declaration.methods().iter().any(method_match) {
        return true;
    }

    if let Some(di) = class_declaration.default_interface() {
        if di.methods().iter().any(method_match) {
            return true;
        }
    }

    for iface in class_declaration.implemented_interfaces() {
        if iface.methods().iter().any(method_match) {
            return true;
        }
    }

    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_decl) = MetadataReader::find_by_name(class_declaration.base_full_name()) {
            let lock = base_decl.read();
            if let Some(base) = lock.as_any().downcast_ref::<ClassDeclaration>() {
                return class_method_matches(base, name);
            }
        }
    }
    false
}

#[cfg(feature = "classic")]
pub(crate) fn class_property_matches(class_declaration: &ClassDeclaration, name: &str) -> bool {
    if class_declaration
        .properties()
        .iter()
        .any(|p| p.name() == name)
    {
        return true;
    }

    if let Some(di) = class_declaration.default_interface() {
        if di.properties().iter().any(|p| p.name() == name) {
            return true;
        }
    }

    for iface in class_declaration.implemented_interfaces() {
        if iface.properties().iter().any(|p| p.name() == name) {
            return true;
        }
    }

    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_decl) = MetadataReader::find_by_name(class_declaration.base_full_name()) {
            let lock = base_decl.read();
            if let Some(base) = lock.as_any().downcast_ref::<ClassDeclaration>() {
                return class_property_matches(base, name);
            }
        }
    }
    false
}

#[cfg(feature = "classic")]
pub(crate) fn class_has_member_named(class_declaration: &ClassDeclaration, name: &str) -> bool {
    class_method_matches(class_declaration, name) || class_property_matches(class_declaration, name)
}

/// Collects all properties in the class hierarchy, each paired with the full
/// name of the WinRT class that declares that property. For static properties
/// this lets callers retrieve the correct activation factory (e.g. UIElement's
/// factory, not Panel's, for `UIElement.PointerPressedEvent`).
#[cfg(feature = "classic")]
pub(crate) fn collect_class_properties_with_declaring(
    class_declaration: &ClassDeclaration,
) -> Vec<(PropertyDeclaration, String)> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    extend_properties_with_declaring(
        class_declaration,
        class_declaration.full_name(),
        &mut result,
        &mut seen,
    );
    result
}

#[cfg(feature = "classic")]
fn extend_properties_with_declaring(
    class_declaration: &ClassDeclaration,
    declaring_name: &str,
    result: &mut Vec<(PropertyDeclaration, String)>,
    seen: &mut HashSet<String>,
) {
    for property in class_declaration.properties() {
        if seen.insert(property.name().to_string()) {
            result.push((property.clone(), declaring_name.to_string()));
        }
    }
    if let Some(di) = class_declaration.default_interface() {
        for property in di.properties() {
            if seen.insert(property.name().to_string()) {
                result.push((property.clone(), declaring_name.to_string()));
            }
        }
    }
    for iface in class_declaration.implemented_interfaces() {
        for property in iface.properties() {
            if seen.insert(property.name().to_string()) {
                result.push((property.clone(), declaring_name.to_string()));
            }
        }
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_decl) = MetadataReader::find_by_name(class_declaration.base_full_name()) {
            let base_lock = base_decl.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                extend_properties_with_declaring(base_class, base_class.full_name(), result, seen);
            }
        }
    }
}

/// Walk the class hierarchy to find which WinRT class actually declares a given
/// static property. Returns the full class name (e.g. "Windows.UI.Xaml.UIElement").
#[cfg(feature = "classic")]
#[cfg_attr(not(feature = "napi_engine"), allow(dead_code))]
pub(crate) fn find_static_property_declaring_class(
    class_declaration: &ClassDeclaration,
    name: &str,
) -> Option<String> {
    if class_declaration
        .properties()
        .iter()
        .any(|p| p.name() == name && p.is_static())
    {
        return Some(class_declaration.full_name().to_string());
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_decl) = MetadataReader::find_by_name(class_declaration.base_full_name()) {
            let base_lock = base_decl.read();
            if let Some(base_class) = base_lock.as_any().downcast_ref::<ClassDeclaration>() {
                return find_static_property_declaring_class(base_class, name);
            }
        }
    }
    None
}

#[cfg_attr(not(feature = "napi_engine"), allow(dead_code))]
pub(crate) fn find_event_methods(
    class_declaration: &ClassDeclaration,
    name: &str,
) -> Option<(MethodDeclaration, MethodDeclaration)> {
    let check = |events: &[EventDeclaration]| -> Option<(MethodDeclaration, MethodDeclaration)> {
        events
            .iter()
            .find(|e| e.name() == name)
            .map(|e| (e.add_method().clone(), e.remove_method().clone()))
    };

    if let Some(m) = check(class_declaration.events()) {
        return Some(m);
    }
    if let Some(di) = class_declaration.default_interface() {
        if let Some(m) = check(di.events()) {
            return Some(m);
        }
    }
    for iface in class_declaration.implemented_interfaces() {
        if let Some(m) = check(iface.events()) {
            return Some(m);
        }
    }
    if !class_declaration.base_full_name().is_empty() {
        if let Some(base_decl) = MetadataReader::find_by_name(class_declaration.base_full_name()) {
            let lock = base_decl.read();
            if let Some(base) = lock.as_any().downcast_ref::<ClassDeclaration>() {
                return find_event_methods(base, name);
            }
        }
    }
    None
}

#[cfg(feature = "classic")]
pub(crate) fn find_interface_event_methods(
    declaration: &dyn Declaration,
    name: &str,
) -> Option<(MethodDeclaration, MethodDeclaration)> {
    let events: &[EventDeclaration] = if let Some(iface) = declaration
        .as_any()
        .downcast_ref::<metadata::declarations::interface_declaration::InterfaceDeclaration>()
    {
        iface.events()
    } else if let Some(iface) = declaration
        .as_any()
        .downcast_ref::<metadata::declarations::interface_declaration::generic_interface_instance_declaration::GenericInterfaceInstanceDeclaration>()
    {
        iface.events()
    } else {
        return None;
    };
    events
        .iter()
        .find(|e| e.name() == name)
        .map(|e| (e.add_method().clone(), e.remove_method().clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_parameter_kinds() {
        assert_eq!(param_kind_of("Int32"), ParamKind::Number);
        assert_eq!(param_kind_of("Double"), ParamKind::Number);
        assert_eq!(param_kind_of("Boolean"), ParamKind::Boolean);
        assert_eq!(param_kind_of("String"), ParamKind::String);
        assert_eq!(param_kind_of("UInt8[]"), ParamKind::Array);
        assert_eq!(param_kind_of("Object"), ParamKind::Any);
        assert_eq!(param_kind_of("Guid"), ParamKind::Any);
        assert_eq!(param_kind_of("Windows.Foundation.IReference<Int32>"), ParamKind::Any);
        assert_eq!(param_kind_of("ByRef Windows.Foundation.Rect"), ParamKind::Any);
    }

    #[test]
    fn enum_number_rules_out_an_object_overload() {
        // AppWindow.SetPresenter(AppWindowPresenterKind) vs SetPresenter(AppWindowPresenter)
        assert_eq!(arg_fits(ParamKind::Number, ArgKind::Number), Some(true));
        assert_eq!(arg_fits(ParamKind::Reference, ArgKind::Number), None);
        assert_eq!(arg_fits(ParamKind::Reference, ArgKind::Object), Some(true));
        assert_eq!(arg_fits(ParamKind::Number, ArgKind::Object), None);
    }

    #[test]
    fn possible_conversions_stay_open() {
        // a string may still become a Uri, a number a TimeSpan
        assert_eq!(arg_fits(ParamKind::Reference, ArgKind::String), Some(false));
        assert_eq!(arg_fits(ParamKind::Struct, ArgKind::Number), Some(false));
        assert_eq!(arg_fits(ParamKind::Any, ArgKind::Boolean), Some(false));
        assert_eq!(arg_fits(ParamKind::String, ArgKind::Nullish), Some(false));
    }
}

/// `__nsNativeKind(fullName)`: `"type"` for a type JS may reach by that name, `"namespace"` for a
/// namespace, `None` otherwise. `ns:native` namespaces export only the types they declare.
pub(crate) fn native_kind(full_name: &str) -> Option<&'static str> {
    use metadata::declarations::declaration::DeclarationKind;
    let declaration = MetadataReader::find_by_name(full_name)?;
    if !MetadataReader::visible_to_js(&declaration) {
        return None;
    }
    let kind = declaration.read().kind();
    match kind {
        DeclarationKind::Namespace => Some("namespace"),
        DeclarationKind::Class
        | DeclarationKind::Interface
        | DeclarationKind::GenericInterface
        | DeclarationKind::Enum
        | DeclarationKind::Struct
        | DeclarationKind::Delegate
        | DeclarationKind::GenericDelegate => Some("type"),
        _ => None,
    }
}
