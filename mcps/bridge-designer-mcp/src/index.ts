import { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { z } from 'zod';
import { Engine, json } from './engine';

const engine = new Engine();

const server = new McpServer({
  name: 'bridge-designer',
  version: '1.0.0',
});

function ok(data: unknown) {
  return { content: [{ type: 'text' as const, text: json(data) }] };
}

function fail(err: unknown) {
  const message = err instanceof Error ? err.message : String(err);
  return { content: [{ type: 'text' as const, text: json({ error: message }) }], isError: true };
}

const stockShape = {
  material: z
    .string()
    .optional()
    .describe('CS (carbon steel), HSS (high-strength low-alloy), or QTS (quenched and tempered). Default CS.'),
  section: z.string().optional().describe('Bar or Tube. Default Bar.'),
  size_mm: z
    .number()
    .int()
    .optional()
    .describe('Square size in millimetres. Default 200. See list_stock for allowed sizes.'),
};

server.tool(
  'list_conditions',
  'List standard ASCE Bridge Designer site/load scenarios. Tags look like 64A: two-digit geometry id plus A-D for load/deck (A standard+medium deck, B heavy+medium, C standard+high deck, D heavy+high). Filter rather than dumping all ~392.',
  {
    span_m: z.number().optional().describe('Exact span in metres (multiples of 4).'),
    has_pier: z.boolean().optional(),
    has_arch: z.boolean().optional(),
    has_anchorage: z.boolean().optional(),
    load: z.enum(['standard', 'heavy']).optional(),
    letter: z.enum(['A', 'B', 'C', 'D']).optional(),
  },
  async (filters) => {
    try {
      const list = engine.listConditions(filters);
      return ok({ count: list.length, conditions: list });
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'get_condition',
  'Details for one design-conditions tag, including prescribed deck/support joints.',
  { tag: z.string().describe('e.g. 01A, 64A, 16A') },
  async ({ tag }) => {
    try {
      return ok(engine.getCondition(tag));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'list_stock',
  'Materials, cross-sections, and available member sizes in millimetres.',
  {},
  async () => ok(engine.listStock()),
);

server.tool(
  'list_templates',
  'Standard truss templates (Pratt/Howe/Warren through or deck, arches, cable-stayed, etc.) valid for the current bridge conditions, or for a given tag.',
  { tag: z.string().optional() },
  async ({ tag }) => {
    try {
      return ok(engine.listTemplates(tag));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'list_samples',
  'Built-in sample bridges shipped with Bridge Designer.',
  {},
  async () => ok(engine.listSamples()),
);

server.tool(
  'new_bridge',
  'Start a new empty design under a standard conditions tag. Prescribed deck and support joints are created; you still need members (apply_template or add_member).',
  {
    tag: z.string().describe('Design conditions tag, e.g. 01A'),
    designed_by: z.string().optional(),
    project_id: z.string().optional(),
  },
  async ({ tag, designed_by, project_id }) => {
    try {
      return ok(engine.newBridge(tag, designed_by, project_id));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'apply_template',
  'Lay a named standard truss template onto the current bridge as real joints and members. Replaces nothing already drawn; adds missing joints/members. Default stock is 200 mm carbon-steel bar.',
  { name: z.string().describe('Exact template name from list_templates'), ...stockShape },
  async ({ name, material, section, size_mm }) => {
    try {
      return ok(engine.applyTemplate(name, { material, section, size_mm }));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'load_sample',
  'Load a built-in sample by name (e.g. PrattDeckTruss) or scenario tag (e.g. 01A).',
  { name: z.string() },
  async ({ name }) => {
    try {
      return ok(engine.loadSample(name));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'add_joint',
  'Add a free joint at world coordinates in metres. Snaps to the 0.25 m design grid. Deck joints are already prescribed.',
  { x: z.number(), y: z.number() },
  async ({ x, y }) => {
    try {
      return ok(engine.addJoint(x, y));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'add_member',
  'Add a member between two joint numbers (1-based). Splits automatically if other joints lie on the segment.',
  {
    joint_a: z.number().int(),
    joint_b: z.number().int(),
    ...stockShape,
  },
  async ({ joint_a, joint_b, material, section, size_mm }) => {
    try {
      return ok(engine.addMember(joint_a, joint_b, { material, section, size_mm }));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'set_member_stock',
  'Change material, section, and/or size of one or more members.',
  {
    members: z.array(z.number().int()).describe('1-based member numbers'),
    ...stockShape,
  },
  async ({ members, material, section, size_mm }) => {
    try {
      return ok(engine.setMemberStock(members, { material, section, size_mm }));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'delete_members',
  'Delete members by 1-based number.',
  { members: z.array(z.number().int()) },
  async ({ members }) => {
    try {
      return ok(engine.deleteMembers(members));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'delete_joints',
  'Delete free (not prescribed) joints that have no remaining members.',
  { joints: z.array(z.number().int()) },
  async ({ joints }) => {
    try {
      return ok(engine.deleteJoints(joints));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'get_state',
  'Current bridge: conditions, joints, members. Does not run the load test.',
  {},
  async () => {
    try {
      return ok(engine.getState());
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'analyze',
  'Run the official Bridge Designer load test and cost calculation. Status is pass, fail-load, fail-slenderness, or unstable. Member forces: tension positive, compression reported as a positive magnitude against compressive strength. For the on-screen member table (size, slenderness, force/strength ratios), use member_table.',
  {},
  async () => {
    try {
      return ok(engine.analyze());
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'member_table',
  'The Bridge Designer member table: #, material type, cross section, size (mm), length (m), slenderness, compression force/strength, tension force/strength. Also lists underused members (governing ratio below max_ratio, with slenderness room to shrink).',
  {
    max_ratio: z
      .number()
      .min(0.1)
      .max(0.99)
      .optional()
      .describe('Governing-ratio cutoff for the underused list. Default 0.85.'),
  },
  async ({ max_ratio }) => {
    try {
      return ok(engine.memberTable(max_ratio));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'shrink_underused',
  'Use the member table to downsize members whose governing force/strength ratio is below max_ratio, keeping a passing load test. Skips members that would exceed the slenderness cap.',
  {
    max_ratio: z
      .number()
      .min(0.1)
      .max(0.99)
      .optional()
      .describe('Shrink members with governing ratio below this. Default 0.85.'),
    max_passes: z.number().int().min(1).max(40).optional(),
  },
  async ({ max_ratio, max_passes }) => {
    try {
      return ok(engine.shrinkUnderused({ max_ratio, max_passes }));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'optimize',
  'Grow member sizes until the official load test passes, then optionally shrink members with spare capacity. Uses the real analysis engine, not a heuristic substitute.',
  {
    max_passes: z.number().int().min(1).max(80).optional(),
    shrink: z.boolean().optional().describe('After a pass, try downsizing under-utilized members. Default true.'),
  },
  async ({ max_passes, shrink }) => {
    try {
      return ok(engine.optimize({ max_passes, shrink }));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'save_bdc',
  'Write a .bdc file the local Bridge Designer app can File > Open. Default directory is ~/Documents/Bridges.',
  { path: z.string().optional() },
  async ({ path }) => {
    try {
      return ok(engine.saveBdc(path));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'load_bdc',
  'Load a .bdc file into the current session.',
  { path: z.string() },
  async ({ path }) => {
    try {
      return ok(engine.loadBdc(path));
    } catch (e) {
      return fail(e);
    }
  },
);

server.tool(
  'preview_svg',
  'SVG of the current truss. Prescribed/fixed joints are filled; failing members (if analyzed) are red.',
  {},
  async () => {
    try {
      return { content: [{ type: 'text' as const, text: engine.previewSvg() }] };
    } catch (e) {
      return fail(e);
    }
  },
);

async function main() {
  const transport = new StdioServerTransport();
  await server.connect(transport);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
