// Template blocks for the workflow canvas (#539): every block expands into
// ordinary WorkflowDocument nodes/edges with unique ids, and internal $refs
// are rewritten to the generated ids.
import { describe, expect, it } from "vitest";
import { WORKFLOW_BLOCKS, materializeBlock } from "../../lib/workflow-canvas/blocks";

describe("workflow template blocks", () => {
  it("ships people, data, flow and AI blocks covering the required starter patterns", () => {
    const ids = new Set(WORKFLOW_BLOCKS.map((b) => b.id));
    for (const expected of [
      "data-template-notification",
      "notify-team",
      "human-task",
      "approval-gate",
      "wait-follow-up",
      "branch-if-this",
      "ai-triage-review",
    ]) {
      expect(ids.has(expected), `block ${expected}`).toBe(true);
    }
    const categories = new Set(WORKFLOW_BLOCKS.map((b) => b.category));
    expect(categories).toEqual(new Set(["people", "data", "flow", "ai"]));
  });

  it("expands each block into valid nodes and edges with unique ids", () => {
    for (const block of WORKFLOW_BLOCKS) {
      const materialized = materializeBlock(block, new Set(), "tst");
      expect(materialized.nodes.length).toBe(block.nodes.length);
      expect(materialized.edges.length).toBe(block.edges.length);
      const ids = materialized.nodes.map((n) => n.id);
      expect(new Set(ids).size).toBe(ids.length);
      expect(materialized.nodes.every((n) => n.node_type.length > 0)).toBe(true);
      for (const edge of materialized.edges) {
        expect(ids).toContain(edge.from);
        expect(ids).toContain(edge.to);
      }
      expect(ids).toContain(materialized.entryId);
      expect(ids).toContain(materialized.exitId);
    }
  });

  it("rewrites internal value references to the generated node ids", () => {
    const block = WORKFLOW_BLOCKS.find((b) => b.id === "data-template-notification");
    expect(block).toBeDefined();
    const materialized = materializeBlock(block!, new Set(), "abc");
    const send = materialized.nodes.find((n) => n.node_type === "notification.send");
    expect(send).toBeDefined();
    const ref = (send?.params.body as { $ref?: { node?: string; path?: string } })?.$ref;
    const message = materialized.nodes.find((n) => n.node_type === "value.template");
    expect(ref?.node).toBe(message?.id);
    expect(ref?.path).toBe("text");
  });

  it("rewrites a branch block condition to the generated condition node id", () => {
    const block = WORKFLOW_BLOCKS.find((b) => b.id === "branch-if-this");
    expect(block).toBeDefined();
    const materialized = materializeBlock(block!, new Set(), "abc");
    const condition = materialized.nodes.find((n) => n.node_type === "field.equals");
    const branch = materialized.nodes.find((n) => n.node_type === "flow.branch");
    expect(condition).toBeDefined();
    expect(branch?.params.condition).toBe(condition?.id);
  });

  it("avoids colliding with existing ids when inserted twice", () => {
    const block = WORKFLOW_BLOCKS[0]!;
    const first = materializeBlock(block, new Set(), "abc");
    const existing = new Set(first.nodes.map((n) => n.id));
    const second = materializeBlock(block, existing, "abc");
    for (const node of second.nodes) {
      expect(existing.has(node.id)).toBe(false);
    }
  });
});
