import 'reflect-metadata';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { homedir } from 'node:os';
import { Injectable, ReflectiveInjector } from 'injection-js';
import { AnalysisService, AnalysisStatus } from '../../bridge-designer/src/app/shared/services/analysis.service';
import { BridgeCostService } from '../../bridge-designer/src/app/shared/services/bridge-cost.service';
import {
  BridgeService,
  BridgeServiceSessionStateKey,
} from '../../bridge-designer/src/app/shared/services/bridge.service';
import { BridgeSketchDataService } from '../../bridge-designer/src/app/shared/services/bridge-sketch-data.service';
import { BridgeSketchService } from '../../bridge-designer/src/app/shared/services/bridge-sketch.service';
import {
  ContestParametersService,
  SearchStringProvider,
} from '../../bridge-designer/src/app/shared/services/contest-parameters.service';
import {
  DeckType,
  DesignConditions,
  DesignConditionsService,
  LoadType,
} from '../../bridge-designer/src/app/shared/services/design-conditions.service';
import { EventBrokerService } from '../../bridge-designer/src/app/shared/services/event-broker.service';
import {
  InventoryService,
  Material,
  Shape,
} from '../../bridge-designer/src/app/shared/services/inventory.service';
import { DraftingPanelState, PersistenceService } from '../../bridge-designer/src/app/shared/services/persistence.service';
import { SessionStateService } from '../../bridge-designer/src/app/features/session-state/session-state.service';
import { SAMPLE_BRIDGES } from '../../bridge-designer/src/app/features/sample-bridge/sample.service';
import { Joint } from '../../bridge-designer/src/app/shared/classes/joint.model';
import { Member } from '../../bridge-designer/src/app/shared/classes/member.model';
import { Geometry } from '../../bridge-designer/src/app/shared/classes/graphics';
import { DesignGrid, DesignGridDensity } from '../../bridge-designer/src/app/shared/services/design-grid.service';

const STATUS_NAME: Record<AnalysisStatus, string> = {
  [AnalysisStatus.NONE]: 'none',
  [AnalysisStatus.FAILS_SLENDERNESS]: 'fail-slenderness',
  [AnalysisStatus.UNSTABLE]: 'unstable',
  [AnalysisStatus.FAILS_LOAD_TEST]: 'fail-load',
  [AnalysisStatus.PASSES]: 'pass',
};

const GRID = new DesignGrid(DesignGridDensity.FINE);
const DEFAULT_BRIDGES_DIR = join(homedir(), 'Documents', 'Bridges');

export type StockSpec = {
  material?: string;
  section?: string;
  size_mm?: number;
};

export type JointView = {
  number: number;
  x: number;
  y: number;
  prescribed: boolean;
  fixed: boolean;
};

export type MemberView = {
  number: number;
  a: number;
  b: number;
  material: string;
  section: string;
  size_mm: number;
  length_m: number;
  slenderness: number;
  tension?: { force: number; strength: number; status: string; utilization: number };
  compression?: { force: number; strength: number; status: string; utilization: number };
};

/** One row of the app's member table (Test / member list). */
export type MemberTableRow = {
  number: number;
  material_type: string;
  cross_section: string;
  size_mm: number;
  length_m: number;
  slenderness: number;
  compression_force_strength: number;
  tension_force_strength: number;
  governing: number;
};

const STOCK_SIZES = [
  30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, 190, 200, 220, 240, 260,
  280, 300, 320, 340, 360, 400, 500,
];

function nextStockSize(mm: number, dir: 1 | -1): number | undefined {
  const i = STOCK_SIZES.indexOf(mm);
  if (i < 0) return undefined;
  return STOCK_SIZES[i + dir];
}

function pad(s: string | number, n: number, right = false): string {
  const t = String(s);
  return t.length >= n ? t : right ? t + ' '.repeat(n - t.length) : ' '.repeat(n - t.length) + t;
}

function formatMemberTable(rows: MemberTableRow[]): string {
  const header = [
    pad('#', 3, true),
    pad('Material type', 13, true),
    pad('Cross section', 13, true),
    pad('Size (mm)', 9),
    pad('Length (m)', 10),
    pad('Slenderness', 11),
    pad('Compression force/strength', 27),
    pad('Tension force/strength', 23),
  ].join('  ');
  const lines = rows.map((r) =>
    [
      pad(r.number, 3, true),
      pad(r.material_type, 13, true),
      pad(r.cross_section, 13, true),
      pad(r.size_mm, 9),
      pad(r.length_m.toFixed(2), 10),
      pad(r.slenderness.toFixed(2), 11),
      pad(r.compression_force_strength.toFixed(2), 27),
      pad(r.tension_force_strength.toFixed(2), 23),
    ].join('  '),
  );
  return [header, ...lines].join('\n');
}

function snapWorld(coord: number): number {
  return GRID.xformGridToWorld(GRID.xformWorldToGrid(coord));
}

function loadName(load: LoadType): string {
  return load === LoadType.HEAVY_TRUCK ? 'heavy' : load === LoadType.STANDARD_TRUCK ? 'standard' : 'none';
}

function deckName(deck: DeckType): string {
  return deck === DeckType.HIGH_STRENGTH ? 'high-strength' : deck === DeckType.MEDIUM_STRENGTH ? 'medium-strength' : 'none';
}

function conditionSummary(c: DesignConditions) {
  return {
    tag: c.tag,
    span_m: c.spanLength,
    panel_count: c.panelCount,
    deck_elevation_m: c.deckElevation,
    over_clearance_m: c.overClearance,
    under_clearance_m: c.underClearance,
    load: loadName(c.loadType),
    deck: deckName(c.deckType),
    pier: c.isPier ? (c.isHiPier ? 'high' : 'low') : 'none',
    arch: c.isArch,
    anchorages: c.anchorageCount,
    loaded_joints: c.loadedJointCount,
    fixed_site_cost: c.siteCosts.totalFixedCost,
  };
}

@Injectable()
class EngineCore {
  constructor(
    readonly analysis: AnalysisService,
    readonly cost: BridgeCostService,
    readonly bridge: BridgeService,
    readonly sketches: BridgeSketchService,
    readonly conditions: DesignConditionsService,
    readonly inventory: InventoryService,
    readonly persistence: PersistenceService,
  ) {}
}

export class Engine {
  private readonly core: EngineCore;
  readonly bridgesDir: string;

  constructor(contestParams: string | null = null, bridgesDir: string = DEFAULT_BRIDGES_DIR) {
    const injector = ReflectiveInjector.resolveAndCreate([
      AnalysisService,
      BridgeCostService,
      BridgeService,
      { provide: BridgeServiceSessionStateKey, useValue: {} },
      BridgeSketchService,
      BridgeSketchDataService,
      ContestParametersService,
      DesignConditionsService,
      EventBrokerService,
      InventoryService,
      PersistenceService,
      { provide: SearchStringProvider, useValue: { value: contestParams, verbose: false } },
      { provide: SessionStateService, useValue: { register: () => undefined } },
      EngineCore,
    ]);
    this.core = injector.resolveAndInstantiate(EngineCore) as EngineCore;
    this.bridgesDir = bridgesDir;
    mkdirSync(this.bridgesDir, { recursive: true });
  }

  listConditions(filters?: {
    span_m?: number;
    has_pier?: boolean;
    has_arch?: boolean;
    has_anchorage?: boolean;
    load?: string;
    letter?: string;
  }) {
    const out = [];
    for (let n = 1; n <= 98; n++) {
      for (const letter of ['A', 'B', 'C', 'D']) {
        const tag = `${String(n).padStart(2, '0')}${letter}`;
        const c = this.core.conditions.getStandardConditionsForTag(tag);
        if (!c) continue;
        if (filters?.span_m !== undefined && c.spanLength !== filters.span_m) continue;
        if (filters?.has_pier !== undefined && c.isPier !== filters.has_pier) continue;
        if (filters?.has_arch !== undefined && c.isArch !== filters.has_arch) continue;
        if (filters?.has_anchorage !== undefined && (c.anchorageCount > 0) !== filters.has_anchorage) continue;
        if (filters?.load && loadName(c.loadType) !== filters.load) continue;
        if (filters?.letter && !tag.endsWith(filters.letter.toUpperCase())) continue;
        out.push(conditionSummary(c));
      }
    }
    return out;
  }

  getCondition(tag: string) {
    const c = this.requireConditions(tag);
    return {
      ...conditionSummary(c),
      prescribed_joints: c.prescribedJoints.map((j) => ({
        number: j.number,
        x: j.x,
        y: j.y,
        fixed: j.isFixed,
      })),
    };
  }

  listStock() {
    return {
      materials: this.core.inventory.materials.map((m) => ({
        index: m.index,
        name: m.name,
        short: m.shortName,
        fy_kpa: m.fy,
        cost_per_kg_bar: m.cost[0],
        cost_per_kg_tube: m.cost[1],
      })),
      sections: this.core.inventory.crossSections.map((s) => ({
        index: s.index,
        name: s.name,
        short: s.shortName,
      })),
      sizes_mm: this.core.inventory.getShapes(0).map((s) => s.width),
    };
  }

  listTemplates(tag?: string) {
    const c = tag ? this.requireConditions(tag) : this.requireBridge().designConditions;
    return this.core.sketches
      .getSketchList(c)
      .filter((s) => s.name !== '[none]')
      .map((s) => ({
        name: s.name,
        extra_joints: s.joints.length,
        members: s.members.length,
      }));
  }

  listSamples() {
    return SAMPLE_BRIDGES.map((s) => ({
      scenario: s.scenario,
      name: s.name,
      description: s.description,
    }));
  }

  newBridge(tag: string, designedBy = 'MCP', projectId = 'mcp') {
    const conditions = this.requireConditions(tag);
    const model = this.core.bridge.createBridge(conditions);
    model.designedBy = designedBy;
    model.projectId = projectId;
    model.projectName = 'Dennis H. Mahan Memorial Bridge';
    this.core.bridge.setBridge(model, DraftingPanelState.createNew());
    return this.getState();
  }

  applyTemplate(name: string, stock?: StockSpec) {
    const bridge = this.requireBridge();
    const sketch = this.core.sketches.getSketch(bridge.designConditions, name);
    if (sketch.name === '[none]') {
      const available = this.listTemplates().map((t) => t.name);
      throw new Error(`Unknown template "${name}". Available: ${available.join(', ') || '(none for these conditions)'}`);
    }
    const { material, shape } = this.resolveStock(stock);
    for (const pt of sketch.joints) {
      this.findOrAddJoint(snapWorld(pt.x), snapWorld(pt.y));
    }
    let added = 0;
    for (const m of sketch.members) {
      const a = this.core.bridge.findJointAt({ x: snapWorld(m.a.x), y: snapWorld(m.a.y) });
      const b = this.core.bridge.findJointAt({ x: snapWorld(m.b.x), y: snapWorld(m.b.y) });
      if (!a || !b) continue;
      added += this.insertMember(a, b, material, shape);
    }
    return { added_members: added, ...this.getState() };
  }

  /**
   * Apply a named template with the second chord scaled in Y.
   * Scale 1 is the built-in 4 m depth; 2 is 8 m, 3 is 12 m, etc.
   * Deck joints stay at y=0.
   */
  applyTemplateScaled(name: string, yScale: number, stock?: StockSpec) {
    const bridge = this.requireBridge();
    const sketch = this.core.sketches.getSketch(bridge.designConditions, name);
    if (sketch.name === '[none]') {
      const available = this.listTemplates().map((t) => t.name);
      throw new Error(`Unknown template "${name}". Available: ${available.join(', ') || '(none for these conditions)'}`);
    }
    const { material, shape } = this.resolveStock(stock);
    const mapY = (y: number) => (Math.abs(y) < 1e-9 ? 0 : snapWorld(y * yScale));
    for (const pt of sketch.joints) {
      this.findOrAddJoint(snapWorld(pt.x), mapY(pt.y));
    }
    let added = 0;
    for (const m of sketch.members) {
      const a = this.core.bridge.findJointAt({ x: snapWorld(m.a.x), y: mapY(m.a.y) });
      const b = this.core.bridge.findJointAt({ x: snapWorld(m.b.x), y: mapY(m.b.y) });
      if (!a || !b) continue;
      added += this.insertMember(a, b, material, shape);
    }
    return { added_members: added, depth_m: 4 * yScale, ...this.getState() };
  }

  loadSample(nameOrScenario: string) {
    const key = nameOrScenario.toLowerCase();
    const sample =
      SAMPLE_BRIDGES.find((s) => s.name.toLowerCase() === key) ||
      SAMPLE_BRIDGES.find((s) => s.scenario.toLowerCase() === key) ||
      SAMPLE_BRIDGES.find((s) => `${s.scenario} ${s.name}`.toLowerCase() === key);
    if (!sample) {
      throw new Error(`Unknown sample "${nameOrScenario}". Use list_samples.`);
    }
    const saveSet = this.core.persistence.parseSaveSetText(sample.saveSet);
    this.core.persistence.validateSaveSet(saveSet);
    this.core.bridge.setBridge(saveSet.bridge, saveSet.draftingPanelState);
    return { sample: { scenario: sample.scenario, name: sample.name, description: sample.description }, ...this.getState() };
  }

  addJoint(x: number, y: number) {
    const sx = snapWorld(x);
    const sy = snapWorld(y);
    const existing = this.core.bridge.findJointAt({ x: sx, y: sy });
    if (existing) {
      return { joint: this.viewJoint(existing), created: false };
    }
    const bridge = this.requireBridge();
    if (bridge.joints.length >= DesignConditions.MAX_JOINT_COUNT) {
      throw new Error(`Joint cap ${DesignConditions.MAX_JOINT_COUNT} reached`);
    }
    const joint = new Joint(bridge.joints.length, sx, sy, false);
    bridge.joints.push(joint);
    return { joint: this.viewJoint(joint), created: true };
  }

  addMember(aNumber: number, bNumber: number, stock?: StockSpec) {
    const a = this.requireJoint(aNumber);
    const b = this.requireJoint(bNumber);
    const { material, shape } = this.resolveStock(stock);
    const added = this.insertMember(a, b, material, shape);
    if (added === 0) {
      throw new Error(`Member ${aNumber}-${bNumber} already exists (or is a zero-length pair)`);
    }
    return { added_members: added, ...this.getState() };
  }

  setMemberStock(numbers: number[], stock: StockSpec) {
    const { material, shape } = this.resolveStock(stock);
    const updated: number[] = [];
    for (const n of numbers) {
      const member = this.requireMember(n);
      member.material = material;
      member.shape = shape;
      updated.push(n);
    }
    return { updated, ...this.getState() };
  }

  deleteMembers(numbers: number[]) {
    const bridge = this.requireBridge();
    const drop = new Set(numbers);
    bridge.members.splice(
      0,
      bridge.members.length,
      ...bridge.members.filter((m) => !drop.has(m.number)),
    );
    bridge.members.forEach((m, i) => {
      m.index = i;
    });
    return this.getState();
  }

  deleteJoints(numbers: number[]) {
    const bridge = this.requireBridge();
    const prescribed = bridge.designConditions.prescribedJoints.length;
    for (const n of numbers) {
      const joint = this.requireJoint(n);
      if (joint.index < prescribed) {
        throw new Error(`Joint ${n} is prescribed by the site and cannot be deleted`);
      }
      if (bridge.members.some((m) => m.hasJoint(joint))) {
        throw new Error(`Joint ${n} still has members; delete those first`);
      }
    }
    const drop = new Set(numbers);
    bridge.joints.splice(
      0,
      bridge.joints.length,
      ...bridge.joints.filter((j) => !drop.has(j.number)),
    );
    bridge.joints.forEach((j, i) => {
      j.index = i;
    });
    return this.getState();
  }

  getState() {
    const bridge = this.requireBridge();
    return {
      conditions: conditionSummary(bridge.designConditions),
      designed_by: bridge.designedBy,
      project_id: bridge.projectId,
      project_name: bridge.projectName,
      iteration: bridge.iterationNumber,
      joints: bridge.joints.map((j) => this.viewJoint(j)),
      members: bridge.members.map((m) => this.viewMember(m, false)),
    };
  }

  analyze() {
    this.requireBridge();
    this.core.analysis.analyzeQuietly({ populateBridgeMembers: true });
    const status = STATUS_NAME[this.core.analysis.status];
    const fixedCost = this.core.bridge.designConditions.siteCosts.totalFixedCost;
    const memberCost = this.core.cost.bridgeCostModel.totalCost;
    const members = this.core.bridge.bridge.members.map((m) => this.viewMember(m, true));
    const failing = members.filter(
      (m) => m.tension?.status === 'fail' || m.compression?.status === 'fail',
    );
    return {
      status,
      cost: Number((fixedCost + memberCost).toFixed(2)),
      site_cost: Number(fixedCost.toFixed(2)),
      member_cost: Number(memberCost.toFixed(2)),
      joint_count: this.core.bridge.bridge.joints.length,
      member_count: members.length,
      failing_members: failing.map((m) => m.number),
      members,
    };
  }

  /** Peak |uy| on deck joints across load cases, in metres (not exaggerated). */
  deckDeflectionM() {
    this.analyze();
    const analysis = this.core.analysis;
    const nDeck = this.core.bridge.designConditions.loadedJointCount;
    let maxAbs = 0;
    for (let ilc = 0; ilc < 20; ilc++) {
      try {
        for (let j = 0; j < nDeck; j++) {
          const uy = analysis.getJointDisplacementY(ilc, j);
          if (Number.isFinite(uy)) maxAbs = Math.max(maxAbs, Math.abs(uy));
        }
      } catch {
        break;
      }
    }
    return maxAbs;
  }

  /** Same columns as the Bridge Designer member table. */
  memberTable(maxRatio = 0.85) {
    const report = this.analyze();
    const rows: MemberTableRow[] = report.members.map((m) => {
      const compression = Number((m.compression?.utilization ?? 0).toFixed(2));
      const tension = Number((m.tension?.utilization ?? 0).toFixed(2));
      return {
        number: m.number,
        material_type: m.material,
        cross_section: m.section,
        size_mm: m.size_mm,
        length_m: Number(m.length_m.toFixed(2)),
        slenderness: Number(m.slenderness.toFixed(2)),
        compression_force_strength: compression,
        tension_force_strength: tension,
        governing: Number(Math.max(compression, tension).toFixed(2)),
      };
    });
    const limit = this.requireBridge().designConditions.allowableSlenderness || 300;
    const underused = rows.filter((r) => {
      const smaller = nextStockSize(r.size_mm, -1);
      if (!smaller) return false;
      const predictedSlenderness = r.slenderness * (r.size_mm / smaller);
      return r.governing < maxRatio && predictedSlenderness <= limit;
    });
    return {
      status: report.status,
      cost: report.cost,
      columns: [
        '#',
        'Material type',
        'Cross section',
        'Size (mm)',
        'Length (m)',
        'Slenderness',
        'Compression force/strength',
        'Tension force/strength',
      ],
      rows,
      underused,
      table: formatMemberTable(rows),
    };
  }

  /**
   * Walk the member table and downsize rows whose governing force/strength is
   * below `max_ratio`, keeping a passing load test.
   */
  shrinkUnderused(opts?: { max_ratio?: number; max_passes?: number }) {
    const maxRatio = opts?.max_ratio ?? 0.85;
    const maxPasses = opts?.max_passes ?? 12;
    const log: string[] = [];
    let report = this.analyze();
    const start = report.cost;
    for (let pass = 1; pass <= maxPasses; pass++) {
      const table = this.memberTable(maxRatio);
      const candidates = [...table.underused].sort((a, b) => a.governing - b.governing);
      if (candidates.length === 0) {
        log.push(`pass ${pass}: no underused members left under ${maxRatio}`);
        break;
      }
      const sizesByKind = new Map<string, number[]>();
      for (const r of table.rows) {
        const key = `${r.material_type}|${r.cross_section}`;
        const list = sizesByKind.get(key) ?? [];
        if (!list.includes(r.size_mm)) list.push(r.size_mm);
        sizesByKind.set(key, list);
      }
      let kept = 0;
      for (const row of candidates) {
        const key = `${row.material_type}|${row.cross_section}`;
        const used = (sizesByKind.get(key) ?? []).filter((s) => s < row.size_mm).sort((a, b) => b - a);
        const nextInv = nextStockSize(row.size_mm, -1);
        const targets = [...used];
        if (nextInv && !targets.includes(nextInv)) targets.push(nextInv);
        let applied: number | undefined;
        for (const smaller of targets) {
          this.setMemberStock([row.number], {
            material: row.material_type,
            section: row.cross_section,
            size_mm: smaller,
          });
          const trial = this.analyze();
          if (trial.status === 'pass' && trial.cost < report.cost - 0.5) {
            report = trial;
            kept++;
            applied = smaller;
            log.push(
              `  #${row.number} ${row.material_type} ${row.cross_section} ${row.size_mm} -> ${smaller} (was ${row.governing.toFixed(2)}) cost ${trial.cost}`,
            );
            const list = sizesByKind.get(key) ?? [];
            if (!list.includes(smaller)) list.push(smaller);
            sizesByKind.set(key, list);
            break;
          }
        }
        if (applied === undefined) {
          this.setMemberStock([row.number], {
            material: row.material_type,
            section: row.cross_section,
            size_mm: row.size_mm,
          });
        }
      }
      log.push(`pass ${pass}: kept ${kept} shrinks, cost ${report.cost}`);
      if (kept === 0) break;
    }
    const table = this.memberTable(maxRatio);
    return {
      log,
      start_cost: start,
      cost: table.cost,
      status: table.status,
      delta: Number((table.cost - start).toFixed(2)),
      table: table.table,
      rows: table.rows,
      underused: table.underused,
    };
  }

  optimize(opts?: { max_passes?: number; shrink?: boolean }) {
    const maxPasses = opts?.max_passes ?? 24;
    const shrink = opts?.shrink ?? true;
    const log: string[] = [];
    let last = this.analyze();
    for (let pass = 1; pass <= maxPasses && last.status !== 'pass'; pass++) {
      if (last.status === 'unstable') {
        log.push(`pass ${pass}: unstable, stopping`);
        break;
      }
      const grown = this.growFailing();
      if (grown === 0) {
        log.push(`pass ${pass}: nothing left to grow`);
        break;
      }
      last = this.analyze();
      log.push(`pass ${pass}: grew ${grown} member(s), status ${last.status}, cost ${last.cost}`);
    }
    if (last.status === 'pass' && shrink) {
      const shrunk = this.shrinkSpare();
      last = this.analyze();
      log.push(`shrink: tried ${shrunk} size step(s), status ${last.status}, cost ${last.cost}`);
      if (last.status !== 'pass') {
        this.growFailing();
        last = this.analyze();
        log.push(`shrink revert: status ${last.status}, cost ${last.cost}`);
      }
    }
    return { log, ...last };
  }

  saveBdc(filePath?: string) {
    const bridge = this.requireBridge();
    const name = `${bridge.designConditions.tag}-${bridge.projectId || 'bridge'}.bdc`.replace(/[^\w.-]+/g, '_');
    const dest = resolve(filePath && filePath.length > 0 ? filePath : join(this.bridgesDir, name));
    mkdirSync(dirname(dest), { recursive: true });
    const text = this.core.persistence.encryptSaveSetAsText(this.core.bridge.saveSetText);
    writeFileSync(dest, text, 'utf8');
    return { path: dest, bytes: text.length, ...this.getState().conditions };
  }

  loadBdc(filePath: string) {
    const text = readFileSync(resolve(filePath), 'utf8');
    const saveSet = this.core.persistence.parseSaveSetText(text);
    this.core.persistence.validateSaveSet(saveSet);
    this.core.bridge.setBridge(saveSet.bridge, saveSet.draftingPanelState);
    return { path: resolve(filePath), ...this.getState() };
  }

  previewSvg(): string {
    const bridge = this.requireBridge();
    const pad = 8;
    const xs = bridge.joints.map((j) => j.x);
    const ys = bridge.joints.map((j) => j.y);
    const minX = Math.min(...xs, 0);
    const maxX = Math.max(...xs, 1);
    const minY = Math.min(...ys, -1);
    const maxY = Math.max(...ys, 1);
    const w = maxX - minX || 1;
    const h = maxY - minY || 1;
    const width = 720;
    const height = Math.max(220, Math.round((h / w) * width) + 40);
    const sx = (x: number) => pad + ((x - minX) / w) * (width - 2 * pad);
    const sy = (y: number) => height - pad - ((y - minY) / h) * (height - 2 * pad);
    const lines = bridge.members.map((m) => {
      const fail = m.tensionStatus === 'fail' || m.compressionStatus === 'fail';
      const color = fail ? '#c0392b' : '#2c3e50';
      return `<line x1="${sx(m.a.x).toFixed(1)}" y1="${sy(m.a.y).toFixed(1)}" x2="${sx(m.b.x).toFixed(1)}" y2="${sy(m.b.y).toFixed(1)}" stroke="${color}" stroke-width="2"/>`;
    });
    const dots = bridge.joints.map((j) => {
      const fill = j.isFixed ? '#1a5276' : '#f4f6f7';
      return `<circle cx="${sx(j.x).toFixed(1)}" cy="${sy(j.y).toFixed(1)}" r="4" fill="${fill}" stroke="#1a5276"/>`;
    });
    return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" style="background:#c0ffff">${lines.join('')}${dots.join('')}</svg>`;
  }

  private requireConditions(tag: string): DesignConditions {
    const c = this.core.conditions.getStandardConditionsForTag(tag.toUpperCase());
    if (!c) throw new Error(`Unknown design-conditions tag "${tag}". Use list_conditions.`);
    return c;
  }

  private requireBridge() {
    const bridge = this.core.bridge.bridge;
    if (!bridge.designConditions.tag || bridge.version < 0) {
      throw new Error('No bridge loaded. Call new_bridge, load_sample, or load_bdc first.');
    }
    return bridge;
  }

  private requireJoint(number: number): Joint {
    const joint = this.requireBridge().joints[number - 1];
    if (!joint) throw new Error(`No joint ${number}`);
    return joint;
  }

  private requireMember(number: number): Member {
    const member = this.requireBridge().members[number - 1];
    if (!member) throw new Error(`No member ${number}`);
    return member;
  }

  private findOrAddJoint(x: number, y: number): Joint {
    const existing = this.core.bridge.findJointAt({ x, y });
    if (existing) return existing;
    const bridge = this.requireBridge();
    const joint = new Joint(bridge.joints.length, x, y, false);
    bridge.joints.push(joint);
    return joint;
  }

  private insertMember(a: Joint, b: Joint, material: Material, shape: Shape): number {
    if (a === b) return 0;
    const bridge = this.requireBridge();
    const transecting = bridge.joints
      .filter((j) => Geometry.isPointOnSegment(j, a, b))
      .sort(
        (x, y) => Geometry.distanceSquared2DPoints(x, a) - Geometry.distanceSquared2DPoints(y, a),
      );
    const points = [a, ...transecting, b];
    let added = 0;
    for (let i = 0; i < points.length - 1; i++) {
      const pa = points[i];
      const pb = points[i + 1];
      if (bridge.members.some((m) => m.hasJoints(pa, pb))) continue;
      if (bridge.members.length >= DesignConditions.MAX_MEMBER_COUNT) {
        throw new Error(`Member cap ${DesignConditions.MAX_MEMBER_COUNT} reached`);
      }
      const member = new Member(bridge.members.length, pa, pb, material, shape);
      bridge.members.push(member);
      added++;
    }
    return added;
  }

  private resolveStock(stock?: StockSpec): { material: Material; shape: Shape } {
    const useful = InventoryService.USEFUL_STOCK.toMaterialAndShape()!;
    let material = useful.material;
    let shape = useful.shape;
    if (stock?.material) {
      const key = stock.material.toLowerCase();
      const found = this.core.inventory.materials.find(
        (m) => m.shortName.toLowerCase() === key || m.name.toLowerCase().includes(key),
      );
      if (!found) throw new Error(`Unknown material "${stock.material}". Use CS, HSS, or QTS.`);
      material = found;
    }
    let sectionIndex = shape.section.index;
    if (stock?.section) {
      const key = stock.section.toLowerCase();
      const found = this.core.inventory.crossSections.find(
        (s) => s.shortName.toLowerCase() === key || s.name.toLowerCase().includes(key),
      );
      if (!found) throw new Error(`Unknown section "${stock.section}". Use Bar or Tube.`);
      sectionIndex = found.index;
    }
    if (stock?.size_mm !== undefined) {
      const found = this.core.inventory.getShapes(sectionIndex).find((s) => s.width === stock.size_mm);
      if (!found) {
        const sizes = this.core.inventory.getShapes(sectionIndex).map((s) => s.width).join(', ');
        throw new Error(`Unknown size ${stock.size_mm} mm. Available: ${sizes}`);
      }
      shape = found;
    } else {
      shape = this.core.inventory.getShape(sectionIndex, shape.sizeIndex);
    }
    return { material, shape };
  }

  private growFailing(): number {
    const members = this.requireBridge().members;
    let grown = 0;
    for (const member of members) {
      const limit = this.requireBridge().designConditions.allowableSlenderness || 300;
      const slender = member.slenderness > limit;
      const fail =
        member.tensionStatus === 'fail' || member.compressionStatus === 'fail' || slender;
      if (!fail) continue;
      const next = InventoryService.getShapeWithSizeIncrement(member.shape, 1);
      if (next !== member.shape) {
        member.shape = next;
        grown++;
      }
    }
    return grown;
  }

  private shrinkSpare(): number {
    const members = this.requireBridge().members;
    const ranked = members
      .map((m) => ({
        m,
        util: Math.max(m.tensionForceStrengthRatio || 0, m.compressionForceStrengthRatio || 0),
      }))
      .filter((x) => x.util < 0.55)
      .sort((a, b) => a.util - b.util);
    let steps = 0;
    for (const { m } of ranked) {
      const prev = InventoryService.getShapeWithSizeIncrement(m.shape, -1);
      if (prev === m.shape) continue;
      const before = m.shape;
      m.shape = prev;
      this.core.analysis.analyzeQuietly({ populateBridgeMembers: true });
      if (this.core.analysis.status !== AnalysisStatus.PASSES) {
        m.shape = before;
      } else {
        steps++;
      }
    }
    return steps;
  }

  private viewJoint(j: Joint): JointView {
    const prescribed = j.index < this.requireBridge().designConditions.prescribedJoints.length;
    return { number: j.number, x: j.x, y: j.y, prescribed, fixed: j.isFixed };
  }

  private viewMember(m: Member, withForces: boolean): MemberView {
    const view: MemberView = {
      number: m.number,
      a: m.a.number,
      b: m.b.number,
      material: m.material.shortName,
      section: m.shape.section.shortName,
      size_mm: m.shape.width,
      length_m: Number(m.lengthM.toFixed(3)),
      slenderness: Number(m.slenderness.toFixed(1)),
    };
    if (withForces && !Number.isNaN(m.maxTension)) {
      view.tension = {
        force: Number(m.maxTension.toFixed(1)),
        strength: Number(m.tensionStrength.toFixed(1)),
        status: m.tensionStatus,
        utilization: Number(m.tensionForceStrengthRatio.toFixed(3)),
      };
      view.compression = {
        force: Number(m.maxCompression.toFixed(1)),
        strength: Number(m.compressionStrength.toFixed(1)),
        status: m.compressionStatus,
        utilization: Number(m.compressionForceStrengthRatio.toFixed(3)),
      };
    }
    return view;
  }
}

export function json(data: unknown): string {
  return JSON.stringify(data, null, 2);
}
