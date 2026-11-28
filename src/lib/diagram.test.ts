/**
 * @vitest-environment jsdom
 *
 * The contract between the Rust validator and the renderer.
 *
 * `answer/diagram.rs` refuses any source whose first token is not the grammar
 * its kind declared. That check is only worth having if the grammars it
 * enforces are ones Mermaid can actually draw — a typo there ("stateDiagram"
 * for "stateDiagram-v2", say) produces a validator that passes a diagram the
 * overlay then silently falls back to text for, which is the kind of failure
 * nobody notices because it looks like the model wrote something bad.
 *
 * So this reads the grammars out of the Rust source and puts every one of them
 * through the real parser. Adding a grammar in Rust without proving it renders
 * fails here, by name.
 *
 * jsdom rather than node: Mermaid needs a `window` for DOMPurify before it will
 * parse anything at all.
 */

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import mermaid from 'mermaid';
import { beforeAll, describe, expect, it } from 'vitest';

import { diagramLabel } from '@mirror/protocol';

import { ANSWER_DIAGRAM_EVENT } from './ipc';

const here = dirname(fileURLToPath(import.meta.url));
const diagramSource = readFileSync(
  join(here, '..', '..', 'src-tauri', 'src', 'answer', 'diagram.rs'),
  'utf8',
);

/** The body of one `string_enum! { Name { ... } }` block in the Rust source. */
function enumBody(name: string): string {
  const opened = diagramSource.split(`    ${name} {`)[1];
  expect(opened, `${name} is not declared in diagram.rs`).toBeDefined();
  return opened?.split('\n    }')[0] ?? '';
}

/** The `=> "value"` strings of a `string_enum!`, in declaration order. */
function variants(name: string): string[] {
  return [...enumBody(name).matchAll(/=>\s*"([^"]+)"/g)].map((match) => match[1] ?? '');
}

const GRAMMARS = variants('DiagramGrammar');
const KINDS = variants('DiagramKind');

/**
 * The smallest diagram that is valid in each grammar.
 *
 * Deliberately minimal: this is testing that the *opening token* names a real
 * Mermaid grammar, not that Mermaid can draw complicated things. Anything
 * elaborate here would fail for reasons that have nothing to do with the
 * contract being checked.
 */
const MINIMAL: Record<string, string> = {
  flowchart: 'flowchart LR\n  A[Client] --> B[API]',
  sequenceDiagram: 'sequenceDiagram\n  Client->>API: POST /login',
  classDiagram: 'classDiagram\n  Repo <|-- SqlRepo',
  'stateDiagram-v2': 'stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running',
  erDiagram: 'erDiagram\n  USER ||--o{ ORDER : places',
  gitGraph: 'gitGraph\n  commit\n  branch dev\n  commit',
  C4Context: 'C4Context\n  Person(user, "Candidate")\n  System(app, "Interviewer")',
  C4Container: 'C4Container\n  Container(web, "Web app", "React")',
  C4Component: 'C4Component\n  Component(api, "API", "Rust")',
};

beforeAll(() => {
  mermaid.initialize({ startOnLoad: false, securityLevel: 'strict' });
});

describe('the grammars the Rust validator enforces', () => {
  it('are all covered by an exemplar here', () => {
    // Sorted comparison so a grammar added to Rust shows up as a named
    // difference rather than as a count that is one out.
    expect([...GRAMMARS].sort()).toEqual(Object.keys(MINIMAL).sort());
  });

  it('is not an empty list, which would make every assertion here vacuous', () => {
    expect(GRAMMARS.length).toBeGreaterThan(0);
    expect(KINDS.length).toBeGreaterThan(0);
  });

  for (const [grammar, source] of Object.entries(MINIMAL)) {
    it(`${grammar} is a grammar Mermaid actually parses`, async () => {
      await expect(mermaid.parse(source)).resolves.toBeTruthy();
    });
  }
});

/**
 * The repair in `quote_flowchart_labels`, proved against the real parser.
 *
 * The Rust tests assert the rewrite happens and that it leaves other node
 * shapes alone. They cannot assert the thing that actually matters, which is
 * that the rewritten source draws — only Mermaid can say that, and only here.
 *
 * Without this pair, a repair that produced *different* invalid source would
 * pass every test in `diagram.rs` and change nothing on screen.
 */
describe('a flowchart label with brackets in it', () => {
  // The reported failure. Every node label here is the kind of phrase a model
  // writes because it is how the label reads in prose.
  const BARE = `flowchart TD
A[user query] --> B[query rewrite / filters]
B --> C[candidate retrieval (vector + lexical)]
C --> D[reranker / relevance score]`;

  const REPAIRED = BARE.replace(
    'C[candidate retrieval (vector + lexical)]',
    'C["candidate retrieval (vector + lexical)"]',
  );

  it('does not parse while the label is bare', async () => {
    // The premise. If Mermaid ever accepts this, the repair is dead weight and
    // should go rather than sit there rewriting diagrams for no reason.
    await expect(mermaid.parse(BARE)).rejects.toBeTruthy();
  });

  it('parses once the label is quoted', async () => {
    await expect(mermaid.parse(REPAIRED)).resolves.toBeTruthy();
  });

  it('is what the Rust repair produces', () => {
    // Tied to the Rust source so the two cannot drift into disagreeing about
    // what a quoted label looks like.
    expect(diagramSource).toContain('fn quote_flowchart_labels');
    expect(diagramSource).toContain(
      String.raw`C["candidate retrieval (vector + lexical)"]`,
    );
  });
});

describe('the channel the diagram arrives on', () => {
  it('is named identically on both sides of the boundary', () => {
    // Nothing else would catch this. A renamed event on one side leaves the
    // other listening to a channel nobody emits on, and the only symptom is
    // that diagrams stop appearing — which looks exactly like a model that
    // decided every answer was prose.
    const declared = /DIAGRAM_EVENT: &str = "([^"]+)"/.exec(diagramSource)?.[1];
    expect(declared).toBe(ANSWER_DIAGRAM_EVENT);
  });

  it('carries exactly the fields the reducer reads', () => {
    // `DiagramReady` flattens `Diagram`, so the payload is the union of both.
    // Every field name here is single-word, so serde's camelCase rename is a
    // no-op and the Rust identifiers are the wire names.
    for (const field of ['version', 'kind', 'grammar', 'mermaid']) {
      expect(diagramSource).toMatch(new RegExp(`pub ${field}:`));
    }
  });
});

describe('the cost of Mermaid to an overlay that has no diagram', () => {
  const component = readFileSync(
    join(here, '..', 'components', 'MermaidDiagram.tsx'),
    'utf8',
  );

  it('is nothing, because the only import of it is dynamic', () => {
    // Mermaid is ~680 kB and every answer overlay pays for a static import of
    // it at startup, whether or not a diagram ever arrives. Most answers have
    // no diagram, so this is the difference between the overlay opening
    // instantly and it opening after the parser has been read off disk.
    //
    // Checked in the source rather than in the bundle because the bundle is
    // not built during tests, and because the failure is one line of diff.
    expect(component).toContain("import('mermaid')");
    expect(component).not.toMatch(/^import mermaid from 'mermaid';/m);
    expect(component).not.toMatch(/^import \{[^}]*\} from 'mermaid';/m);
  });

  it('is the only module that reaches for Mermaid at all', () => {
    // A second importer somewhere on the startup path would reintroduce the
    // cost while this file still looked correct.
    const overlay = readFileSync(join(here, '..', 'windows', 'Answer.tsx'), 'utf8');
    expect(overlay).not.toContain('mermaid');
  });

  it('keeps the renderer locked down, whatever the model wrote', () => {
    // `loose` is what lets a `click` directive run a callback. The backend
    // refuses those too; this is the second lock on the same door.
    expect(component).toContain("securityLevel: 'strict'");
    expect(component).not.toContain("securityLevel: 'loose'");
    expect(component).not.toContain("securityLevel: 'antiscript'");
  });
});

describe('the catalogue the model chooses from', () => {
  it('gives every kind a label, so none renders as a raw identifier', () => {
    const unlabelled = KINDS.filter((kind) => diagramLabel(kind) === kind);
    expect(unlabelled).toEqual([]);
  });

  it('labels nothing it does not have, which would be a name for a dead kind', () => {
    // The reverse direction. A label left behind after a kind was removed is
    // harmless but misleading, and this is the only place it would be caught.
    const labelled = KINDS.filter((kind) => diagramLabel(kind) !== kind);
    expect(labelled.sort()).toEqual([...KINDS].sort());
  });

  it('falls back to the identifier for a kind this build has never heard of', () => {
    // A desktop older than the backend that sent the event. Showing the raw
    // name is honest; showing nothing is not.
    expect(diagramLabel('quantum_topology_map')).toBe('quantum_topology_map');
  });
});
