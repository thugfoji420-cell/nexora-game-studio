import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, normalize, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import * as ts from "typescript";

/**
 * Analysis engine for the autonomous approval guard (test-only).
 *
 * The Vitest suite `src/pages/autonomousApprovalGuard.test.ts` owns the rules and
 * their assertions; this module owns the reading: it parses every guarded surface
 * and every service module with the TypeScript compiler API, derives approval
 * identity from the Tauri command each helper invokes, resolves imports (including
 * re-export barrels), builds a symbol-keyed call graph, and computes the
 * interaction-reachable and autonomous-reachable sets.
 *
 * Nothing here runs at import time: `analyseApprovalGuard()` is the only entry
 * point, so importing the module cannot touch the filesystem and cannot change
 * what the guard concludes.
 */

const SRC_ROOT = fileURLToPath(new URL("..", import.meta.url));

/** Every UI surface that can approve an asset today. */
export const APPROVAL_SURFACES: readonly string[] = [
  "pages/StudioChatPage.tsx",
  "components/SmartBrainImagePanel.tsx",
  "components/SmartTaskCard.tsx",
  "pages/HunyuanGeneratorPage.tsx",
  "pages/ImageApprovalPage.tsx",
  "pages/ImageGeneratorPage.tsx",
  "pages/Model3dReviewPage.tsx",
  "pages/MaterialStudioPage.tsx",
];

/** One approval helper use, located and classified. */
export type ApprovalUse = {
  helper: string;
  line: number;
  /** `file#function` of the enclosing named function, or null at module scope. */
  scope: string | null;
  inInteraction: boolean;
  namesConsent: boolean;
  via: string | null;
};

/** An approval helper and the Tauri command it invokes. */
export type HelperContract = { helper: string; command: string; module: string };

/** One guarded surface's contribution to the analysis. */
export type ApprovalSurfaceReport = {
  file: string;
  plainUses: ApprovalUse[];
  consentUses: ApprovalUse[];
  /** Parser diagnostics; any entry means the surface's graph is incomplete. */
  recovery: string[];
};

/** Everything the guard rules read, produced by {@link analyseApprovalGuard}. */
export type ApprovalGuardAnalysis = {
  contracts: HelperContract[];
  helperByName: Map<string, HelperContract>;
  /** `*_autonomous` helpers: the only commands the backend gates on a grant. */
  consentScoped: Set<string>;
  /** `approve_*` helpers with no consent gate of their own. */
  plainApprovals: Set<string>;
  surfaces: ApprovalSurfaceReport[];
  plainUses: Array<ApprovalUse & { file: string }>;
  userReachable: Set<string>;
  autonomousReachable: Set<string>;
  seeds: string[];
  rootEvidence: Map<string, Set<string>>;
  outsideReferences: string[];
  outsideRecovery: string[];
  /**
   * The sweep's file universe: every `.ts`/`.tsx` file under `src`, in path
   * order. Surfaces, service modules and test files appear here too — they are
   * read by their own passes instead of by the reference walk — so a caller can
   * prove the sweep covered the tree instead of passing over an empty list.
   */
  sweptFiles: string[];
};

/** A plain or consent-scoped approval use, tagged with the surface it came from. */
export const describeUse = (use: ApprovalUse & { file: string }): string =>
  `${use.file}:${use.line} ${use.helper}${use.via ? ` (${use.via})` : ""} in ${use.scope ?? "<module>"}`;

/**
 * Read the repository and return everything the guard rules need. The returned
 * sets and maps are the ones the engine computed; callers must not mutate them.
 *
 * @param sources Source text to analyse for a surface, keyed by its `src`-relative
 *   file. The guard's tests use it to state a fixture shape without putting fake
 *   approval code in the app; omitted, every surface is read from disk.
 */
export function analyseApprovalGuard(
  sources: Readonly<Record<string, string>> = {},
): ApprovalGuardAnalysis {

  /* ------------------------------------------------------------------------- *
   * Structural analysis — every approval surface, parsed and symbol-resolved.
   *
   * Approval is reachable from eight files, so each of them is parsed with the
   * TypeScript compiler API, identifiers are resolved through their imports
   * (including re-export barrels), and the result is a symbol-keyed call graph.
   * The rules that data is read against live in the Vitest suite; this module
   * only reads source:
   *
   *   - helper identity and its Tauri command are derived from every
   *     `src/services/*.ts` module, so a new approval command cannot escape the
   *     analysis, and each command keeps its own contract: image and 3D
   *     approvals have a consent-scoped twin, `approve_textured_asset` does not
   *     (it is gated on the material job alone), which is modelled rather than
   *     folded into the others;
   *   - parser recovery is reported rather than absorbed, so an incomplete tree
   *     cannot silently shrink the graph;
   *   - every `.ts`/`.tsx` file under `src` is swept the same way, so a helper
   *     referenced outside the covered surfaces is still seen;
   *   - autonomy is read from source evidence, in five classes — a consent-bearing
   *     parameter, a timer registration, a consent-scoped approval, a grant/revoke
   *     lifecycle call, or a consent-card presenter — never from a function's name.
   * ------------------------------------------------------------------------- */

  const SURFACES = APPROVAL_SURFACES;
  const SURFACE_FILES = new Set(SURFACES);

  // A fixture key that names no surface would silently analyse the real file and
  // let a typo pass as a fixture, so unknown keys are rejected before any parse.
  const UNKNOWN_SOURCES = Object.keys(sources)
    .filter((file) => !SURFACE_FILES.has(file))
    .sort();
  if (UNKNOWN_SOURCES.length > 0) {
    throw new Error(
      `analyseApprovalGuard: source overrides must name an approval surface; unknown: ${UNKNOWN_SOURCES.join(", ")}`,
    );
  }

  // An override must be real source text. An empty body would analyse an empty
  // surface and pass any assertion that only looks for absences, and a non-string
  // cannot be parsed at all, so both are rejected with the offending key named.
  const INVALID_SOURCES = Object.entries(sources)
    .filter(([, text]) => typeof text !== "string" || text.trim().length === 0)
    .map(([file]) => file)
    .sort();
  if (INVALID_SOURCES.length > 0) {
    throw new Error(
      `analyseApprovalGuard: source overrides must be non-empty source text; invalid: ${INVALID_SOURCES.join(", ")}`,
    );
  }

  const toSrcPath = (path: string) => relative(SRC_ROOT, path).split(sep).join("/");

  function sourceFiles(): string[] {
    const files: string[] = [];
    const walkDir = (directory: string) => {
      for (const entry of readdirSync(directory)) {
        const path = join(directory, entry);
        if (statSync(path).isDirectory()) {
          walkDir(path);
          continue;
        }
        if (!/\.(ts|tsx)$/.test(path)) continue;
        files.push(path);
      }
    };
    walkDir(SRC_ROOT);
    return files.sort();
  }

  /** Resolve a relative import specifier to a `src`-relative module path. */
  function resolveSpecifier(fromFile: string, specifier: string): string {
    return specifier.startsWith(".")
      ? toSrcPath(normalize(join(dirname(join(SRC_ROOT, fromFile)), specifier)))
      : specifier;
  }

  const PARSE_CACHE = new Map<string, ts.SourceFile>();

  function parseSource(path: string, kind: ts.ScriptKind, text?: string): ts.SourceFile {
    if (text !== undefined) {
      return ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, kind);
    }
    const cacheKey = `${kind}:${path}`;
    const cached = PARSE_CACHE.get(cacheKey);
    if (cached) return cached;
    const parsed = ts.createSourceFile(path, readFileSync(path, "utf8"), ts.ScriptTarget.Latest, true, kind);
    PARSE_CACHE.set(cacheKey, parsed);
    return parsed;
  }

  /**
   * TypeScript never throws on bad syntax: it returns a recovered tree plus
   * `parseDiagnostics`. Reading them is the only way to know the graph is whole.
   */
  function recoveryDiagnostics(parsed: ts.SourceFile): readonly ts.Diagnostic[] {
    return (parsed as unknown as { parseDiagnostics?: readonly ts.Diagnostic[] }).parseDiagnostics ?? [];
  }

  function describeDiagnostic(parsed: ts.SourceFile, diagnostic: ts.Diagnostic): string {
    const { line, character } = parsed.getLineAndCharacterOfPosition(diagnostic.start ?? 0);
    return `${toSrcPath(parsed.fileName)}:${line + 1}:${character + 1} TS${diagnostic.code} ${ts.flattenDiagnosticMessageText(
      diagnostic.messageText,
      " ",
    )}`;
  }

  /* ---- approval identity, derived from the service modules ---- */

  function invokedCommand(node: ts.Node): string | null {
    let command: string | null = null;
    const visit = (current: ts.Node) => {
      if (command) return;
      if (
        ts.isCallExpression(current) &&
        ts.isIdentifier(current.expression) &&
        current.expression.text === "invoke"
      ) {
        const first = current.arguments[0];
        if (first && ts.isStringLiteralLike(first)) {
          command = first.text;
          return;
        }
      }
      current.forEachChild(visit);
    };
    visit(node);
    return command;
  }

  function helperContracts(moduleFile: string, moduleName: string): HelperContract[] {
    const parsed = parseSource(join(SRC_ROOT, moduleFile), ts.ScriptKind.TS);
    const contracts: HelperContract[] = [];
    parsed.forEachChild((node) => {
      if (!ts.isVariableStatement(node)) return;
      for (const declaration of node.declarationList.declarations) {
        if (!ts.isIdentifier(declaration.name) || !declaration.initializer) continue;
        const command = invokedCommand(declaration.initializer);
        if (command) contracts.push({ helper: declaration.name.text, command, module: moduleName });
      }
    });
    return contracts;
  }

  // Module identity is extensionless (`services/approval`) so it matches the paths
  // an import specifier resolves to; the file path keeps the extension for reading.
  const SERVICE_MODULES = readdirSync(join(SRC_ROOT, "services"))
    .filter((name) => name.endsWith(".ts") && !name.endsWith(".d.ts") && !/\.test\.ts$/.test(name))
    .map((name) => ({ file: `services/${name}`, module: `services/${name.replace(/\.ts$/, "")}` }))
    .sort((left, right) => left.module.localeCompare(right.module));

  const HELPER_CONTRACTS = SERVICE_MODULES.flatMap((entry) => helperContracts(entry.file, entry.module));
  const HELPER_BY_NAME = new Map(
    HELPER_CONTRACTS.map((contract): [string, HelperContract] => [contract.helper, contract]),
  );

  /**
   * `src/types/core.ts` re-exports the service helpers. Resolving those barrels
   * (including chains of them and `export *`) keeps an import routed through one
   * from silently escaping the guard.
   */
  const EXPORT_ORIGIN = new Map<string, string>();

  function buildExportOrigins(): void {
    for (const contract of HELPER_CONTRACTS) {
      EXPORT_ORIGIN.set(`${contract.module}#${contract.helper}`, contract.helper);
    }
    const modules = sourceFiles().filter((path) => !/[/\\]services[/\\]/.test(path));
    let changed = true;
    while (changed) {
      changed = false;
      for (const path of modules) {
        const file = toSrcPath(path);
        if (/\.test\.(ts|tsx)$/.test(file)) continue;
        const parsed = parseSource(path, ts.ScriptKind.TSX);
        parsed.forEachChild((node) => {
          if (!ts.isExportDeclaration(node)) return;
          if (!node.moduleSpecifier || !ts.isStringLiteralLike(node.moduleSpecifier)) return;
          const from = resolveSpecifier(file, node.moduleSpecifier.text);
          if (node.exportClause && ts.isNamedExports(node.exportClause)) {
            for (const element of node.exportClause.elements) {
              const origin = EXPORT_ORIGIN.get(`${from}#${(element.propertyName ?? element.name).text}`);
              if (!origin) continue;
              const key = `${file}#${element.name.text}`;
              if (EXPORT_ORIGIN.get(key) === origin) continue;
              EXPORT_ORIGIN.set(key, origin);
              changed = true;
            }
            return;
          }
          if (node.exportClause) return; // `export * as ns` is not a helper path
          for (const [key, origin] of [...EXPORT_ORIGIN]) {
            if (!key.startsWith(`${from}#`)) continue;
            const target = `${file}#${key.slice(from.length + 1)}`;
            if (EXPORT_ORIGIN.get(target) === origin) continue;
            EXPORT_ORIGIN.set(target, origin);
            changed = true;
          }
        });
      }
    }
  }

  buildExportOrigins();

  /** The approval helper an import binding ultimately names, through any barrel. */
  function helperFromImport(binding: ImportBinding | undefined, member?: string): string | null {
    if (!binding) return null;
    const exported = member ?? binding.imported;
    if (!exported) return null;
    return EXPORT_ORIGIN.get(`${binding.module}#${exported}`) ?? null;
  }

  /** The consent-scoped twins: the only commands the backend gates on a grant. */
  const CONSENT_SCOPED = new Set(
    HELPER_CONTRACTS.filter((contract) => contract.command.endsWith("_autonomous")).map(
      (contract) => contract.helper,
    ),
  );
  /** Plain approvals: `approve_*` commands with no consent gate of their own. */
  const PLAIN_APPROVALS = new Set(
    HELPER_CONTRACTS.filter(
      (contract) => contract.command.startsWith("approve_") && !contract.command.endsWith("_autonomous"),
    ).map((contract) => contract.helper),
  );

  /**
   * The autonomy control plane: `grant_autonomy_consent` / `revoke_autonomy_consent`.
   * Calling one of these is source-level proof that the function is an autonomy
   * boundary — it either opens a grant or retires one — regardless of its name.
   */
  const CONSENT_LIFECYCLE = new Set(
    HELPER_CONTRACTS.filter((contract) => contract.command.includes("autonomy_consent")).map(
      (contract) => contract.helper,
    ),
  );

  /** Timers are the repository's background execution registration. */
  const SCHEDULERS = new Set([
    "setInterval",
    "setTimeout",
    "setImmediate",
    "queueMicrotask",
    "requestAnimationFrame",
  ]);

  function isSchedulerCall(node: ts.CallExpression): boolean {
    const callee = node.expression;
    if (ts.isIdentifier(callee)) return SCHEDULERS.has(callee.text);
    if (ts.isPropertyAccessExpression(callee) && ts.isIdentifier(callee.name)) {
      const object = callee.expression;
      return (
        ts.isIdentifier(object) &&
        (object.text === "window" || object.text === "globalThis") &&
        SCHEDULERS.has(callee.name.text)
      );
    }
    return false;
  }

  /* ---- per-surface parsing and call-graph construction ---- */

  type ImportBinding = { module: string; imported: string | null };

  type Surface = {
    file: string;
    parsed: ts.SourceFile;
    plainUses: ApprovalUse[];
    consentUses: ApprovalUse[];
    /** `file#function` -> keys it calls or passes as a value. */
    edges: Map<string, Set<string>>;
    defined: Set<string>;
    imports: Map<string, ImportBinding>;
    aliases: Map<string, string>;
    /** local names referenced by an interaction prop (as callee or prop value). */
    interactionRefs: Set<string>;
    recovery: string[];
    /** `file#function` (or a synthetic scheduled scope) -> why it is autonomous. */
    roots: Map<string, Set<string>>;
    /** functions that build a `kind: "consent"` card — the autonomy prompt. */
    presentsConsent: Set<string>;
  };

  function functionInitializer(initializer: ts.Expression): ts.Expression | null {
    if (ts.isArrowFunction(initializer) || ts.isFunctionExpression(initializer)) return initializer;
    if (ts.isCallExpression(initializer) && ts.isIdentifier(initializer.expression)) {
      const first = initializer.arguments[0];
      if (first && (ts.isArrowFunction(first) || ts.isFunctionExpression(first))) return first;
    }
    return null;
  }

  /** Consent evidence: a parameter named for the grant it carries. */
  function namesConsentParameter(
    parameters: readonly ts.ParameterDeclaration[],
    parsed: ts.SourceFile,
  ): boolean {
    return parameters.some((parameter) => /consent/i.test(parameter.name.getText(parsed)));
  }

  /**
   * An object literal's function value, with the key form it was written in.
   * A `PropertyAssignment` exists only inside an object literal in the TypeScript
   * AST, so no parent check is needed to keep this to object properties.
   */
  function propertyFunction(
    node: ts.Node,
  ): { name: string; fn: ts.ArrowFunction | ts.FunctionExpression; stringKey: boolean } | null {
    if (!ts.isPropertyAssignment(node)) return null;
    if (!ts.isIdentifier(node.name) && !ts.isStringLiteralLike(node.name)) return null;
    const fn = functionInitializer(node.initializer);
    if (!fn || (!ts.isArrowFunction(fn) && !ts.isFunctionExpression(fn))) return null;
    return { name: node.name.text, fn, stringKey: ts.isStringLiteralLike(node.name) };
  }

  function declaredFunctionName(node: ts.Node, parsed: ts.SourceFile): string | null {
    if (ts.isFunctionDeclaration(node) || ts.isMethodDeclaration(node)) {
      return node.name && ts.isIdentifier(node.name) ? node.name.text : null;
    }
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer) {
      return functionInitializer(node.initializer) ? node.name.text : null;
    }
    const property = propertyFunction(node);
    if (!property) return null;
    // An identifier key has always been named. A string key is named only when the
    // function it holds takes a consent — the form F3 added evidence for. Naming an
    // unrelated `{ "save": function () { … } }` would move approval ownership out of
    // the scope that really contains it, and could invent an autonomous root. A
    // string-keyed function that would give other evidence (a lifecycle call, a
    // consent card) stays unnamed too: that evidence lands on the enclosing scope,
    // which is conservative — it can widen autonomy, never hide a root — and is the
    // behaviour before the property form was recognised.
    if (!property.stringKey) return property.name;
    return namesConsentParameter(property.fn.parameters, parsed) ? property.name : null;
  }

  /** `import { a as b, c } from "…"`, `import * as ns from "…"`. */
  function collectImports(parsed: ts.SourceFile, moduleOf: (specifier: string) => string): Map<string, ImportBinding> {
    const imports = new Map<string, ImportBinding>();
    parsed.forEachChild((node) => {
      if (!ts.isImportDeclaration(node) || !ts.isStringLiteralLike(node.moduleSpecifier)) return;
      const module = moduleOf(node.moduleSpecifier.text);
      const bindings = node.importClause?.namedBindings;
      if (!bindings) return;
      if (ts.isNamespaceImport(bindings)) {
        imports.set(bindings.name.text, { module, imported: null });
        return;
      }
      for (const element of bindings.elements) {
        imports.set(element.name.text, {
          module,
          imported: (element.propertyName ?? element.name).text,
        });
      }
    });
    return imports;
  }

  function analyseSurface(file: string, text?: string): Surface {
    const path = join(SRC_ROOT, file);
    const parsed = parseSource(path, ts.ScriptKind.TSX, text);
    const moduleOf = (specifier: string) => resolveSpecifier(file, specifier);

    const plainUses: ApprovalUse[] = [];
    const consentUses: ApprovalUse[] = [];
    const edges = new Map<string, Set<string>>();
    const defined = new Set<string>();
    const interactionRefs = new Set<string>();
    const interactionRanges: Array<[number, number]> = [];
    const imports = collectImports(parsed, moduleOf);
    const aliases = new Map<string, string>();
    const roots = new Map<string, Set<string>>();
    const presentsConsent = new Set<string>();
    const scopeOverride = new Map<ts.Node, string>();

    const noteRoot = (key: string, reason: string) => {
      const reasons = roots.get(key) ?? new Set<string>();
      reasons.add(reason);
      roots.set(key, reasons);
    };

    const scheduledKey = (node: ts.Node) =>
      `${file}#<scheduled:${parsed.getLineAndCharacterOfPosition(node.getStart(parsed)).line + 1}>`;

    const parametersOf = (node: ts.Node): readonly ts.ParameterDeclaration[] => {
      if ((ts.isFunctionDeclaration(node) || ts.isMethodDeclaration(node)) && node.parameters) {
        return node.parameters;
      }
      if (ts.isVariableDeclaration(node) && node.initializer) {
        const fn = functionInitializer(node.initializer);
        if (fn && (ts.isArrowFunction(fn) || ts.isFunctionExpression(fn))) return fn.parameters;
      }
      // An object literal's function value (`{ run: (consentId) => … }`) declares
      // no binding of its own, but it is still a function a caller can name, so
      // the consent rule has to read its parameters too.
      const property = propertyFunction(node);
      if (property) return property.fn.parameters;
      return [];
    };

    // Pass 1: every named function and every alias of an approval helper, so a
    // call can be resolved before its definition is visited (hoisting, aliases).
    const collectDefinitions = (node: ts.Node) => {
      const declared = declaredFunctionName(node, parsed);
      if (declared) {
        defined.add(declared);
        if (!edges.has(`${file}#${declared}`)) edges.set(`${file}#${declared}`, new Set());
        // Structural autonomy evidence #1: a consent-bearing parameter. A function
        // that carries a grant into its body is an autonomy execution context, no
        // matter what it is called.
        if (namesConsentParameter(parametersOf(node), parsed)) {
          noteRoot(`${file}#${declared}`, "consent parameter");
        }
      }
      // Structural autonomy evidence #2: a callback registered with a timer runs
      // without a user interaction.
      if (ts.isCallExpression(node) && isSchedulerCall(node)) {
        const key = scheduledKey(node);
        if (!edges.has(key)) edges.set(key, new Set());
        noteRoot(key, "scheduled callback");
        for (const argument of node.arguments) {
          if (ts.isArrowFunction(argument) || ts.isFunctionExpression(argument)) scopeOverride.set(argument, key);
        }
      }
      if (
        ts.isVariableDeclaration(node) &&
        ts.isIdentifier(node.name) &&
        node.initializer &&
        ts.isIdentifier(node.initializer)
      ) {
        const target = node.initializer.text;
        const helper = HELPER_BY_NAME.has(target)
          ? target
          : helperFromImport(imports.get(target));
        if (helper) aliases.set(node.name.text, helper);
      }
      node.forEachChild(collectDefinitions);
    };
    collectDefinitions(parsed);

    const scopeKey = (name: string) => `${file}#${name}`;

    /** Resolve a callee expression to a local function key or an approval helper. */
    const resolveCallee = (expression: ts.Expression): { localKey?: string; helper?: string; via: string } | null => {
      if (ts.isIdentifier(expression)) {
        const name = expression.text;
        if (defined.has(name)) return { localKey: scopeKey(name), via: name };
        const alias = aliases.get(name);
        if (alias) return { helper: alias, via: `alias ${name}` };
        const binding = imports.get(name);
        if (binding?.imported) {
          const helper = helperFromImport(binding);
          if (helper) return { helper, via: name };
          if (SURFACE_FILES.has(binding.module)) {
            return { localKey: `${binding.module}#${binding.imported}`, via: name };
          }
        }
        return null;
      }
      // Qualified call through a namespace import, e.g. `model3d.approveImageAsset(…)`.
      // Only an import binding is trusted: an arbitrary object property that happens
      // to share a helper's name is not an approval call.
      if (ts.isPropertyAccessExpression(expression) && ts.isIdentifier(expression.name)) {
        const member = expression.name.text;
        if (ts.isIdentifier(expression.expression)) {
          const binding = imports.get(expression.expression.text);
          if (binding?.imported === null) {
            const helper = helperFromImport(binding, member);
            if (helper) return { helper, via: `${expression.expression.text}.${member}` };
            if (SURFACE_FILES.has(binding.module)) {
              return { localKey: `${binding.module}#${member}`, via: `${expression.expression.text}.${member}` };
            }
          }
        }
        return null;
      }
      return null;
    };

    const withinInteraction = (start: number, end: number) =>
      interactionRanges.some(([from, to]) => start >= from && end <= to);

    const namesConsent = (argument: ts.Expression): boolean => {
      if (ts.isIdentifier(argument)) return /consent/i.test(argument.text);
      if (ts.isPropertyAccessExpression(argument)) return /consent/i.test(argument.name.text);
      return false;
    };

    /** Identifiers inside an interaction prop are reachability only when invoked
     * or handed over whole (`onClick={handleApprove}`) — a bare mention does not
     * grant click reachability. */
    const noteInteraction = (value: ts.Node) => {
      const expression = ts.isJsxExpression(value) && value.expression ? value.expression : value;
      interactionRanges.push([expression.getStart(parsed), expression.getEnd()]);
      const collect = (current: ts.Node) => {
        if (ts.isIdentifier(current)) {
          const parent = current.parent;
          const invoked = parent && ts.isCallExpression(parent) && parent.expression === current;
          if (invoked || current === expression) interactionRefs.add(current.text);
        }
        current.forEachChild(collect);
      };
      collect(expression);
    };

    const recordUse = (use: ApprovalUse, helper: string) => {
      if (PLAIN_APPROVALS.has(helper)) plainUses.push(use);
      if (CONSENT_SCOPED.has(helper)) consentUses.push(use);
    };

    const walk = (node: ts.Node, scope: string | null) => {
      let current = scopeOverride.get(node) ?? scope;
      const declared = declaredFunctionName(node, parsed);
      if (declared) current = scopeKey(declared);

      // Structural autonomy evidence #5: building a `kind: "consent"` card means
      // the function presents the autonomy prompt; whoever calls it dispatches an
      // autonomous flow (resolved after the graph is built).
      if (
        current &&
        ts.isPropertyAssignment(node) &&
        node.name.getText(parsed) === "kind" &&
        ts.isStringLiteralLike(node.initializer) &&
        node.initializer.text === "consent"
      ) {
        presentsConsent.add(current);
      }

      if (ts.isJsxAttribute(node) && /^on[A-Z]/.test(node.name.getText(parsed)) && node.initializer) {
        noteInteraction(node.initializer);
      }
      if (ts.isPropertyAssignment(node) && /^on[A-Z]/.test(node.name.getText(parsed))) {
        noteInteraction(node.initializer);
      }

      if (ts.isCallExpression(node)) {
        const resolved = resolveCallee(node.expression);
        const start = node.getStart(parsed);
        // A call inside an interaction prop is user-gated: it is an entry point in
        // its own right (the identifier is an interaction seed), so it must not
        // propagate autonomy into — or out of — the function that renders the prop.
        const gatedByInteraction = withinInteraction(start, node.getEnd());
        if (isSchedulerCall(node)) {
          // A named callback (`setTimeout(poll, …)`) is scheduled work too.
          const key = scheduledKey(node);
          for (const argument of node.arguments) {
            if (!ts.isIdentifier(argument)) continue;
            const target = resolveCallee(argument);
            if (target?.localKey) edges.get(key)?.add(target.localKey);
          }
        }
        if (resolved?.localKey && current && !gatedByInteraction) edges.get(current)?.add(resolved.localKey);
        if (resolved?.helper) {
          if (current && !gatedByInteraction) edges.get(current)?.add(`helper:${resolved.helper}`);
          // Structural autonomy evidence #3 and #4: making a consent-scoped
          // approval, or touching the grant lifecycle itself.
          if (current && !gatedByInteraction && CONSENT_SCOPED.has(resolved.helper)) {
            noteRoot(current, "consent-scoped approval");
          }
          if (current && !gatedByInteraction && CONSENT_LIFECYCLE.has(resolved.helper)) {
            noteRoot(current, "consent lifecycle call");
          }
          recordUse(
            {
              helper: resolved.helper,
              line: parsed.getLineAndCharacterOfPosition(start).line + 1,
              scope: current,
              inInteraction: gatedByInteraction,
              namesConsent: node.arguments.some(namesConsent),
              via: resolved.via,
            },
            resolved.helper,
          );
        }
      } else if (ts.isIdentifier(node)) {
        // A helper used as a value (`list.map(approveImageAsset)`, `const f = …`),
        // not as a call target and not an import or a member name.
        const parent = node.parent;
        const isCallee = parent && ts.isCallExpression(parent) && parent.expression === node;
        const isMemberName = parent && ts.isPropertyAccessExpression(parent) && parent.name === node;
        const isImport = parent && (ts.isImportSpecifier(parent) || ts.isImportClause(parent) || ts.isNamespaceImport(parent));
        const isExport = parent && ts.isExportSpecifier(parent);
        const isType = parent && ts.isTypeNode(parent);
        if (!isCallee && !isMemberName && !isImport && !isExport && !isType) {
          const helper = PLAIN_APPROVALS.has(node.text)
            ? node.text
            : CONSENT_SCOPED.has(node.text)
              ? node.text
              : (aliases.get(node.text) ?? null);
          if (helper) {
            const start = node.getStart(parsed);
            recordUse(
              {
                helper,
                line: parsed.getLineAndCharacterOfPosition(start).line + 1,
                scope: current,
                inInteraction: withinInteraction(start, node.getEnd()),
                namesConsent: false,
                via: `value ${node.text}`,
              },
              helper,
            );
            if (current && !withinInteraction(node.getStart(parsed), node.getEnd())) {
              edges.get(current)?.add(`helper:${helper}`);
            }
          }
        }
      }

      node.forEachChild((child) => walk(child, current));
    };
    walk(parsed, null);

    return {
      file,
      parsed,
      plainUses,
      consentUses,
      edges,
      defined,
      imports,
      aliases,
      interactionRefs,
      recovery: recoveryDiagnostics(parsed).map((diagnostic) => describeDiagnostic(parsed, diagnostic)),
      roots,
      presentsConsent,
    };
  }

  function closure(seeds: Iterable<string>, edges: Map<string, Set<string>>): Set<string> {
    const reached = new Set<string>(seeds);
    const queue = [...reached];
    while (queue.length > 0) {
      const key = queue.pop()!;
      for (const callee of edges.get(key) ?? []) {
        if (reached.has(callee)) continue;
        reached.add(callee);
        queue.push(callee);
      }
    }
    return reached;
  }

  const ANALYSED = SURFACES.map((file) => analyseSurface(file, sources[file] ?? undefined));

  const EDGES = new Map<string, Set<string>>();
  for (const surface of ANALYSED) {
    for (const [key, callees] of surface.edges) {
      const merged = EDGES.get(key) ?? new Set<string>();
      for (const callee of callees) merged.add(callee);
      EDGES.set(key, merged);
    }
  }

  const ALL_USES = ANALYSED.flatMap((surface) =>
    surface.plainUses.map((use) => ({ ...use, file: surface.file })),
  );

  /** Local names invoked from an interaction prop, resolved to `file#name`. */
  const INTERACTION_SEEDS = ANALYSED.flatMap((surface) =>
    [...surface.interactionRefs]
      .filter((name) => surface.defined.has(name))
      .map((name) => `${surface.file}#${name}`),
  );
  const USER_REACHABLE = closure(INTERACTION_SEEDS, EDGES);

  /**
   * Autonomous roots are derived from source evidence of autonomy, never from a
   * function's name. Five classes of evidence are recognised, numbered the way the
   * comments above number them:
   *   1. it takes a consent-bearing parameter (a grant carried into its body),
   *      including an object literal's function value that takes one
   *      (`{ run: (consentId) => … }`, identifier or string key);
   *   2. it is a callback registered with a timer (`setInterval` / `setTimeout` / …),
   *      which runs with no user interaction;
   *   3. it makes a consent-scoped approval;
   *   4. it calls the grant/revoke lifecycle (`grantAutonomyConsent` /
   *      `revokeAutonomyConsent`, derived from their `autonomy_consent` commands);
   *   5. it builds a `kind: "consent"` card, so whoever calls it dispatches the
   *      autonomy prompt (recorded below as `consent dispatch`).
   * Evidence is recorded per root, so a test can require provenance for every seed
   * and a new execution path cannot become autonomous merely by being named.
   */
  const ROOT_EVIDENCE = new Map<string, Set<string>>();
  const noteRoot = (key: string, reason: string) => {
    const reasons = ROOT_EVIDENCE.get(key) ?? new Set<string>();
    reasons.add(reason);
    ROOT_EVIDENCE.set(key, reasons);
  };
  for (const surface of ANALYSED) {
    for (const [key, reasons] of surface.roots) {
      for (const reason of reasons) noteRoot(key, reason);
    }
  }

  // A caller of a consent-card presenter is the autonomy dispatch itself.
  const CONSENT_PRESENTERS = new Set(ANALYSED.flatMap((surface) => [...surface.presentsConsent]));
  for (const [caller, callees] of EDGES) {
    if ([...callees].some((callee) => CONSENT_PRESENTERS.has(callee))) noteRoot(caller, "consent dispatch");
  }

  const AUTONOMOUS_SEEDS = [...ROOT_EVIDENCE.keys()];
  const AUTONOMOUS_REACHABLE = closure(AUTONOMOUS_SEEDS, EDGES);

  /* ---- the directory sweep, parsed so comments and strings cannot match ---- */

  const OUTSIDE_REFERENCES: string[] = [];
  const OUTSIDE_RECOVERY: string[] = [];
  const SWEPT_FILES = sourceFiles().map(toSrcPath);
  for (const file of SWEPT_FILES) {
    if (SURFACE_FILES.has(file) || file.startsWith("services/") || /\.test\.(ts|tsx)$/.test(file)) continue;
    const parsed = parseSource(join(SRC_ROOT, file), ts.ScriptKind.TSX);
    OUTSIDE_RECOVERY.push(...recoveryDiagnostics(parsed).map((diagnostic) => describeDiagnostic(parsed, diagnostic)));
    const visit = (node: ts.Node) => {
      if (ts.isIdentifier(node) && (PLAIN_APPROVALS.has(node.text) || CONSENT_SCOPED.has(node.text))) {
        const parent = node.parent;
        const isImport = parent && (ts.isImportSpecifier(parent) || ts.isImportClause(parent) || ts.isNamespaceImport(parent));
        const isExport = parent && ts.isExportSpecifier(parent);
        const isMemberName = parent && ts.isPropertyAccessExpression(parent) && parent.name === node;
        const isTypeNode = parent && ts.isTypeNode(parent);
        if (!isImport && !isExport && !isMemberName && !isTypeNode) {
          const { line } = parsed.getLineAndCharacterOfPosition(node.getStart(parsed));
          OUTSIDE_REFERENCES.push(`${file}:${line + 1} ${node.text}`);
        }
      }
      node.forEachChild(visit);
    };
    visit(parsed);
  }
  return {
    contracts: HELPER_CONTRACTS,
    helperByName: HELPER_BY_NAME,
    consentScoped: CONSENT_SCOPED,
    plainApprovals: PLAIN_APPROVALS,
    surfaces: ANALYSED.map((surface) => ({
      file: surface.file,
      plainUses: surface.plainUses,
      consentUses: surface.consentUses,
      recovery: surface.recovery,
    })),
    plainUses: ALL_USES,
    userReachable: USER_REACHABLE,
    autonomousReachable: AUTONOMOUS_REACHABLE,
    seeds: AUTONOMOUS_SEEDS,
    rootEvidence: ROOT_EVIDENCE,
    outsideReferences: OUTSIDE_REFERENCES,
    outsideRecovery: OUTSIDE_RECOVERY,
    sweptFiles: SWEPT_FILES,
  };
}
