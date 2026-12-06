use std::{collections::BTreeSet, ffi::CString, path::Path};

use oxc_allocator::Allocator;
use oxc_ast::{AstKind, ast::*};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use rquickjs::qjs;

use super::Diagnostic;
use crate::{api::Permission, reference::ApiReference, runtime};

// Both parsers report source locations in bytes. Index ECMAScript line endings,
// not just LF, so multiline calls and escaped/Unicode identifiers point to the
// offending property in the author's actual file.
struct Lines(Vec<usize>);

impl Lines {
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        let mut chars = source.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            match c {
                '\r' if chars.next_if(|(_, c)| *c == '\n').is_some() => starts.push(i + 2),
                '\r' | '\n' | '\u{2028}' | '\u{2029}' => starts.push(i + c.len_utf8()),
                _ => (),
            }
        }
        Self(starts)
    }

    fn at(&self, offset: usize) -> usize {
        self.0.partition_point(|&start| start <= offset)
    }
}

// The safe rquickjs eval API always executes global scripts. Use the same VM,
// strictness and script (not module/function-body) grammar with COMPILE_ONLY.
// No bootstrap, bindings, module loader, jobs or guest code run in this context.
fn compile(path: &Path, source: &str, lines: &Lines) -> Result<(), Diagnostic> {
    let bytes = CString::new(source).map_err(|e| {
        Diagnostic::new(
            path,
            lines.at(e.nul_position()),
            "JavaScript source contains a NUL byte.",
        )
    })?;
    let (_rt, context) =
        runtime::guest_context().map_err(|e| Diagnostic::new(path, 1, e.to_string()))?;
    context.with(|ctx| {
        let raw = ctx.as_raw().as_ptr();
        // SAFETY: QuickJS receives a live context and NUL-terminated buffers
        // for the duration of JS_Eval. Its owned result is released exactly once.
        unsafe {
            let compiled = qjs::JS_Eval(
                raw,
                bytes.as_ptr(),
                source.len() as _,
                c"guest".as_ptr(),
                (qjs::JS_EVAL_TYPE_GLOBAL
                    | qjs::JS_EVAL_FLAG_STRICT
                    | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as _,
            );
            let failed = qjs::JS_IsException(compiled);
            qjs::JS_FreeValue(raw, compiled);
            if !failed {
                return Ok(());
            }
        }
        // Only compiler-created exceptions exist in this pristine VM. No guest
        // getters or stack formatters can run when inspecting the error.
        let error = ctx.catch().into_exception();
        let line = error
            .as_ref()
            .and_then(|e| e.stack())
            .and_then(|stack| {
                stack.lines().find_map(|s| {
                    s.trim()
                        .strip_prefix("at guest:")?
                        .split(':')
                        .next()?
                        .parse()
                        .ok()
                })
            })
            .unwrap_or(1);
        let message = error
            .and_then(|e| e.message())
            .unwrap_or_else(|| "compilation failed".into());
        Err(Diagnostic::new(path, line, format!("QuickJS: {message}")))
    })
}

pub(crate) fn validate(
    path: &Path,
    source: &str,
    permissions: &BTreeSet<Permission>,
    reference: &ApiReference,
) -> Vec<Diagnostic> {
    let lines = Lines::new(source);
    if let Err(error) = compile(path, source, &lines) {
        return vec![error];
    }
    let arena = Allocator::default();
    let ast = Parser::new(&arena, source, SourceType::script()).parse();
    let mut visitor = Check {
        path,
        lines,
        permissions,
        reference,
        diagnostics: vec![],
        depth: 0,
        local_this: 0,
    };
    for error in ast.diagnostics.errors() {
        let line = visitor.lines.at(error
            .labels
            .first()
            .map_or(0, |label| label.offset() as usize));
        visitor
            .diagnostics
            .push(Diagnostic::new(path, line, error.to_string()));
    }
    visitor.visit_program(&ast.program);
    visitor.diagnostics
}

struct Check<'s> {
    path: &'s Path,
    lines: Lines,
    permissions: &'s BTreeSet<Permission>,
    reference: &'s ApiReference,
    diagnostics: Vec<Diagnostic>,
    depth: usize,
    local_this: usize,
}

impl Check<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            self.path,
            self.lines.at(span.start as usize),
            message,
        ));
    }

    // Return true only when the entire path is accounted for. All other
    // expressions must still be visited, including dynamic property expressions.
    fn method(&mut self, member: &MemberExpression<'_>, args: Option<&[Argument<'_>]>) -> bool {
        let Some(group) = member.object().get_member_expr() else {
            return false;
        };
        let Some((_, namespace)) = group.static_property_info() else {
            return false;
        };
        let Some((span, name)) = member.static_property_info() else {
            return false;
        };
        if !api_root(group.object()) {
            return false;
        }
        let Some(signature) = self.reference.method(namespace, name) else {
            self.error(
                span,
                format!("api.{namespace}.{name} is not in the installed API reference."),
            );
            return true;
        };
        if let Some(p) = signature.permission
            && !self.permissions.contains(&p)
        {
            self.error(
                span,
                format!(
                    "api.{namespace}.{name} requires the {} manifest permission.",
                    p.as_str()
                ),
            );
        }
        match args {
            None => self.error(
                span,
                format!("Call api.{namespace}.{name} directly; API methods cannot be aliased."),
            ),
            // Extra JS arguments are ignored; spread lengths are known only at runtime.
            Some(args)
                if args.len() < signature.required
                    && !args.iter().any(|a| matches!(a, Argument::SpreadElement(_))) =>
            {
                self.error(
                    span,
                    format!(
                        "Missing required arguments for api.{namespace}.{name}({}).",
                        signature.params
                    ),
                );
            }
            _ => (),
        }
        true
    }
}

fn api_root(expr: &Expression<'_>) -> bool {
    expr.is_specific_id("api")
}

impl<'a> Visit<'a> for Check<'_> {
    fn visit_expression(&mut self, expr: &Expression<'a>) {
        // Even flat source such as x.x.x.… can form an arbitrarily deep AST.
        if self.depth == 128 {
            self.error(
                expr.span(),
                "This expression is too deeply nested to check.",
            );
            return;
        }
        self.depth += 1;
        walk::walk_expression(self, expr);
        self.depth -= 1;
    }

    fn enter_node(&mut self, kind: AstKind<'a>) {
        if matches!(kind, AstKind::Function(_) | AstKind::Class(_)) {
            self.local_this += 1;
        }
    }

    fn leave_node(&mut self, kind: AstKind<'a>) {
        if matches!(kind, AstKind::Function(_) | AstKind::Class(_)) {
            self.local_this -= 1;
        }
    }

    fn visit_this_expression(&mut self, it: &ThisExpression) {
        if self.local_this == 0 {
            self.error(
                it.span,
                "Do not access the global object through this; call api methods directly.",
            );
        }
    }

    fn visit_identifier_reference(&mut self, id: &IdentifierReference<'a>) {
        match id.name.as_str() {
            "api" => self.error(
                id.span,
                "Do not alias or destructure api; call a named api method directly.",
            ),
            "globalThis" => self.error(
                id.span,
                "Do not access the global object; call api methods directly.",
            ),
            "eval" | "Function" => self.error(
                id.span,
                "Dynamic JavaScript compilation is not available to mods or plugins.",
            ),
            _ => (),
        }
    }

    fn visit_binding_identifier(&mut self, id: &BindingIdentifier<'a>) {
        if id.name == "api" {
            self.error(
                id.span,
                "The name api is reserved for the installed host API.",
            );
        }
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.error(it.span, "Mods and plugins cannot import modules.");
        walk::walk_import_expression(self, it);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Some(member) = call.callee.get_member_expr() {
            if self.method(member, Some(&call.arguments)) {
                self.visit_arguments(&call.arguments);
                return;
            }
            if api_root(member.object())
                && let Some((span, name)) = member.static_property_info()
            {
                self.error(span, format!("api.{name} is not a callable API method."));
                self.visit_arguments(&call.arguments);
                return;
            }
        }
        walk::walk_call_expression(self, call);
    }

    fn visit_member_expression(&mut self, member: &MemberExpression<'a>) {
        if self.method(member, None) {
            return;
        }
        if api_root(member.object()) {
            match member.static_property_info() {
                Some((_, "version")) => (),
                Some((span, name)) => self.error(span, format!("Use a direct call to a named api.{name} method; namespaces cannot be aliased.")),
                None => {
                    self.error(member.span(), "Computed API paths are not allowed; use a statically named method.");
                    if let MemberExpression::ComputedMemberExpression(m) = member { self.visit_expression(&m.expression); }
                }
            }
        } else {
            walk::walk_member_expression(self, member);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn check(source: &str, permissions: &[Permission]) -> Vec<String> {
        let dir = tempdir().unwrap();
        let reference = ApiReference::load(dir.path()).unwrap();
        validate(
            Path::new("notes.js"),
            source,
            &permissions.iter().copied().collect(),
            &reference,
        )
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    #[test]
    fn callbacks_dead_branches_and_template_expressions_use_the_generated_reference() {
        let errors = check(
            "api.events.subscribe(frame => {\r\n  if (false) api.panels.\n    missing(1);\u{2028}  `${api.network.request({})}`;\n  api['exec'].run(['git']);\n});",
            &[],
        );
        for (line, name) in [
            (3, "api.panels.missing"),
            (4, "network manifest permission"),
            (5, "exec manifest permission"),
        ] {
            assert!(
                errors
                    .iter()
                    .any(|e| e.contains(&format!("notes.js:{line}")) && e.contains(name)),
                "{errors:?}"
            );
        }
        assert_eq!(errors.len(), 3);
        assert!(
            check(
                "api['exec'].run(['git']); api.network.request({});",
                &[Permission::Network, Permission::Exec]
            )
            .is_empty()
        );
    }

    #[test]
    fn ignores_noncode_and_does_not_execute_initialization() {
        let source = r#"throw new Error('must not execute');
// api.unknown.method();
/* api.exec.run() */
const re = /api.network.request\(/;
const literal = `api.exec.run()`, string = "api.fake.name()";
api.workspace.focusSession(...['42']);
api.workspace.focusSession('42');"#;
        assert!(check(source, &[]).is_empty());
        let errors = check("let fine = 1;\n\nconst broken = ;", &[]);
        assert!(
            errors[0].contains("notes.js:3") && errors[0].contains("QuickJS"),
            "{errors:?}"
        );
    }

    #[test]
    fn escaped_identifiers_and_missing_required_arguments_use_live_signatures() {
        let errors = check(
            r#"ap\u0069.storage.set("key");
ap\u0069.panels["no\u0070e"]();
api.workspace.focusSession("99");
api.workspace.focusSession(...params);"#,
            &[],
        );
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors[0].contains("notes.js:1:") && errors[0].contains("api.storage.set(key, value)")
        );
        assert!(errors[1].contains("notes.js:2:") && errors[1].contains("api.panels.nope"));
    }

    #[test]
    fn rejects_unresolvable_authority_paths() {
        let errors = check(
            "const a = api;\napi[x].run([]);\nconst {exec} = api;\nconst f = api.exec.run;\nglobalThis['api'];\neval('code');",
            &[],
        );
        for line in 1..=6 {
            assert!(
                errors
                    .iter()
                    .any(|e| e.contains(&format!("notes.js:{line}"))),
                "{errors:?}"
            );
        }
    }
}
