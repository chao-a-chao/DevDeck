import type { GitChangedFile, GitCommitNode, GitFileKind } from "../api/tauri";

// ============================================================================
// 1. Compact Changed-Files Directory Tree Builder
// ============================================================================

export interface GitTreeFolderNode {
  type: "folder";
  /** Unique normalized directory key (e.g. "src/views") used for collapse tracking */
  key: string;
  /** Compacted folder display label (e.g. "src/views" when intermediate dirs have a single child folder) */
  name: string;
  children: GitTreeNode[];
  fileCount: number;
  dominantKind: GitFileKind;
}

export interface GitTreeFileNode {
  type: "file";
  key: string;
  name: string;
  displayPath: string;
  file: GitChangedFile;
}

export type GitTreeNode = GitTreeFolderNode | GitTreeFileNode;

const KIND_PRIORITY: Record<GitFileKind, number> = {
  conflicted: 6,
  deleted: 5,
  modified: 4,
  renamed: 3,
  added: 2,
  untracked: 1,
};

interface RawDirNode {
  name: string;
  key: string;
  dirs: Map<string, RawDirNode>;
  files: GitTreeFileNode[];
}

function stripLeadingPrefix(path: string, prefix: string): string {
  if (!prefix) return path;
  if (path.startsWith(prefix)) {
    return path.slice(prefix.length);
  }
  if (
    path.length >= prefix.length &&
    path.slice(0, prefix.length).toLowerCase() === prefix.toLowerCase()
  ) {
    return path.slice(prefix.length);
  }
  return path;
}

function compareNames(a: string, b: string): number {
  return a.localeCompare(b, undefined, { sensitivity: "base", numeric: true });
}

function finalizeDirNode(raw: RawDirNode): GitTreeFolderNode {
  const childFolders: GitTreeFolderNode[] = Array.from(raw.dirs.values())
    .sort((a, b) => compareNames(a.name, b.name))
    .map(finalizeDirNode);

  const childFiles: GitTreeFileNode[] = [...raw.files].sort((a, b) =>
    compareNames(a.name, b.name)
  );

  // Compact single-child folder chains (VS Code compactFolders style):
  // e.g. `src-tauri` -> `src` -> `process` collapses into `src-tauri/src/process`
  let name = raw.name;
  let key = raw.key;
  let children: GitTreeNode[] = [...childFolders, ...childFiles];

  while (children.length === 1 && children[0].type === "folder") {
    const only = children[0];
    name = `${name}/${only.name}`;
    key = only.key;
    children = only.children;
  }

  let fileCount = 0;
  let dominantKind: GitFileKind = "untracked";
  let bestPrio = 0;

  for (const child of children) {
    if (child.type === "folder") {
      fileCount += child.fileCount;
      const p = KIND_PRIORITY[child.dominantKind];
      if (p > bestPrio) {
        bestPrio = p;
        dominantKind = child.dominantKind;
      }
    } else {
      fileCount += 1;
      const p = KIND_PRIORITY[child.file.kind];
      if (p > bestPrio) {
        bestPrio = p;
        dominantKind = child.file.kind;
      }
    }
  }

  return {
    type: "folder",
    key,
    name,
    children,
    fileCount,
    dominantKind,
  };
}

/**
 * Convert a flat list of changed Git files into a sorted, single-chain-compacted directory tree.
 */
export function buildCompactFileTree(
  files: GitChangedFile[],
  stripPrefix = ""
): GitTreeNode[] {
  const root: RawDirNode = {
    name: "",
    key: "",
    dirs: new Map(),
    files: [],
  };

  for (const file of files) {
    const displayPath = stripLeadingPrefix(file.path, stripPrefix) || file.path;
    const segments = displayPath.split("/").filter(Boolean);
    if (segments.length === 0) continue;

    let cur = root;
    let accKey = "";
    for (let i = 0; i < segments.length - 1; i++) {
      const seg = segments[i];
      accKey = accKey ? `${accKey}/${seg}` : seg;
      let next = cur.dirs.get(seg);
      if (!next) {
        next = { name: seg, key: accKey, dirs: new Map(), files: [] };
        cur.dirs.set(seg, next);
      }
      cur = next;
    }

    const fileName = segments[segments.length - 1];
    cur.files.push({
      type: "file",
      key: file.path,
      name: fileName,
      displayPath,
      file,
    });
  }

  const topFolders = Array.from(root.dirs.values())
    .sort((a, b) => compareNames(a.name, b.name))
    .map(finalizeDirNode);
  const topFiles = [...root.files].sort((a, b) => compareNames(a.name, b.name));

  return [...topFolders, ...topFiles];
}

export function formatDisplayPath(path: string, stripPrefix: string): string {
  return stripLeadingPrefix(path, stripPrefix) || path;
}

// ============================================================================
// 2. Commit DAG Swimlane Layout Engine (SVG Curves & Node Coordinates)
// ============================================================================

export const GIT_GRAPH_ROW_HEIGHT = 30;
export const GIT_GRAPH_LANE_WIDTH = 14;
export const GIT_GRAPH_PAD_X = 11;

export const GIT_LANE_PALETTE = [
  "var(--git-lane-0)",
  "var(--git-lane-1)",
  "var(--git-lane-2)",
  "var(--git-lane-3)",
  "var(--git-lane-4)",
  "var(--git-lane-5)",
] as const;

export const GIT_WORKTREE_COLOR = "var(--signal-warn)";
export const GIT_STAGED_COLOR = "var(--signal-running)";

export type GitVirtualNodeKind = "unstaged" | "staged";

export interface GitGraphEdge {
  d: string;
  color: string;
  dashed: boolean;
}

export interface GitGraphRow {
  rowIndex: number;
  isWorktree: boolean;
  virtualKind: GitVirtualNodeKind | null;
  isHead: boolean;
  isMerge: boolean;
  isUnpushed: boolean;
  col: number;
  cx: number;
  cy: number;
  color: string;
  worktreeCount: number;
  commit: GitCommitNode | null;
}

export interface GitGraphLayout {
  rows: GitGraphRow[];
  edges: GitGraphEdge[];
  maxCols: number;
  graphWidth: number;
  totalHeight: number;
}

interface ActiveLane {
  targetHash: string;
  color: string;
  dashed: boolean;
}

function laneX(col: number): number {
  return GIT_GRAPH_PAD_X + col * GIT_GRAPH_LANE_WIDTH;
}

function makeLinePath(x1: number, y1: number, x2: number, y2: number): string {
  if (Math.abs(x1 - x2) < 0.01) {
    return `M ${x1} ${y1} L ${x2} ${y2}`;
  }
  const dy = y2 - y1;
  const c1y = y1 + dy * 0.58;
  const c2y = y2 - dy * 0.58;
  return `M ${x1} ${y1} C ${x1} ${c1y}, ${x2} ${c2y}, ${x2} ${y2}`;
}

function allocFreeSlot(lanes: Array<ActiveLane | null>, avoidCol = -1): number {
  for (let i = 0; i < lanes.length; i++) {
    if (lanes[i] === null && i !== avoidCol) {
      return i;
    }
  }
  return lanes.length;
}

export interface CommitGraphWorktreeOptions {
  stagedCount: number;
  unstagedCount: number;
  headOid: string | null;
  unpushedHashes?: readonly string[];
}

/**
 * Compute deterministic swimlane coordinates and continuous cubic Bezier SVG paths
 * from topologically sorted Git commits (plus optional unstaged & staged virtual nodes).
 */
export function computeCommitGraphLayout(
  commits: GitCommitNode[],
  worktree?: CommitGraphWorktreeOptions | null
): GitGraphLayout {
  interface InputItem {
    isWorktree: boolean;
    virtualKind: GitVirtualNodeKind | null;
    hash: string;
    parents: string[];
    commit: GitCommitNode | null;
    worktreeCount: number;
  }

  const items: InputItem[] = [];
  const headOid = worktree?.headOid ?? null;
  const stagedCount = worktree?.stagedCount ?? 0;
  const unstagedCount = worktree?.unstagedCount ?? 0;
  const unpushedSet = new Set<string>(worktree?.unpushedHashes ?? []);

  if (unstagedCount > 0) {
    const parentTarget = stagedCount > 0 ? "__STAGED__" : headOid;
    items.push({
      isWorktree: true,
      virtualKind: "unstaged",
      hash: "__UNSTAGED__",
      parents: parentTarget ? [parentTarget] : [],
      commit: null,
      worktreeCount: unstagedCount,
    });
  }

  if (stagedCount > 0) {
    items.push({
      isWorktree: true,
      virtualKind: "staged",
      hash: "__STAGED__",
      parents: headOid ? [headOid] : [],
      commit: null,
      worktreeCount: stagedCount,
    });
  }

  for (const commit of commits) {
    items.push({
      isWorktree: false,
      virtualKind: null,
      hash: commit.hash,
      parents: commit.parents,
      commit,
      worktreeCount: 0,
    });
  }

  const lanes: Array<ActiveLane | null> = [];
  const edges: GitGraphEdge[] = [];
  const rows: GitGraphRow[] = [];

  let nextColorIdx = 0;
  let maxCols = 1;

  const pickColor = (): string => {
    const color = GIT_LANE_PALETTE[nextColorIdx % GIT_LANE_PALETTE.length];
    nextColorIdx += 1;
    return color;
  };

  for (let r = 0; r < items.length; r++) {
    const item = items[r];
    const yTop = r * GIT_GRAPH_ROW_HEIGHT;
    const yMid = yTop + GIT_GRAPH_ROW_HEIGHT / 2;
    const yBot = yTop + GIT_GRAPH_ROW_HEIGHT;

    const matchingCols: number[] = [];
    for (let c = 0; c < lanes.length; c++) {
      if (lanes[c]?.targetHash === item.hash) {
        matchingCols.push(c);
      }
    }

    let nodeCol: number;
    let nodeColor: string;

    if (matchingCols.length > 0) {
      nodeCol = matchingCols[0];
      const primaryLane = lanes[nodeCol]!;
      // Draw incoming primary edge from yTop -> yMid
      edges.push({
        d: makeLinePath(laneX(nodeCol), yTop, laneX(nodeCol), yMid),
        color: primaryLane.color,
        dashed: primaryLane.dashed,
      });

      // Keep distinct semantic colors for staged vs unstaged virtual nodes, and allocate a
      // fresh real solid branch color once we enter HEAD from any dashed virtual edge.
      if (item.virtualKind === "staged") {
        nodeColor = GIT_STAGED_COLOR;
      } else if (item.virtualKind === "unstaged") {
        nodeColor = GIT_WORKTREE_COLOR;
      } else {
        nodeColor = primaryLane.dashed ? pickColor() : primaryLane.color;
      }

      // Converge any additional lanes pointing to the same commit into nodeCol
      for (let i = 1; i < matchingCols.length; i++) {
        const mergeInCol = matchingCols[i];
        const inc = lanes[mergeInCol]!;
        edges.push({
          d: makeLinePath(laneX(mergeInCol), yTop, laneX(nodeCol), yMid),
          color: inc.color,
          dashed: inc.dashed,
        });
        lanes[mergeInCol] = null;
      }
    } else {
      nodeCol = allocFreeSlot(lanes);
      if (nodeCol === lanes.length) {
        lanes.push(null);
      }
      nodeColor =
        item.virtualKind === "staged"
          ? GIT_STAGED_COLOR
          : item.virtualKind === "unstaged"
            ? GIT_WORKTREE_COLOR
            : pickColor();
    }

    // Pass-through lanes stay straight from yTop -> yBot
    for (let c = 0; c < lanes.length; c++) {
      const lane = lanes[c];
      if (!lane || c === nodeCol) continue;
      edges.push({
        d: makeLinePath(laneX(c), yTop, laneX(c), yBot),
        color: lane.color,
        dashed: lane.dashed,
      });
    }

    // Route outgoing parents from yMid -> yBot
    if (item.parents.length === 0) {
      lanes[nodeCol] = null;
    } else {
      const firstParent = item.parents[0];
      const existingFirstCol = lanes.findIndex(
        (l, idx) => idx !== nodeCol && l?.targetHash === firstParent
      );

      if (existingFirstCol >= 0) {
        edges.push({
          d: makeLinePath(laneX(nodeCol), yMid, laneX(existingFirstCol), yBot),
          color: nodeColor,
          dashed: item.isWorktree,
        });
        lanes[nodeCol] = null;
      } else {
        lanes[nodeCol] = {
          targetHash: firstParent,
          color: nodeColor,
          dashed: item.isWorktree,
        };
        edges.push({
          d: makeLinePath(laneX(nodeCol), yMid, laneX(nodeCol), yBot),
          color: nodeColor,
          dashed: item.isWorktree,
        });
      }

      // Secondary parents (merge commits / octopus merges)
      for (let pIdx = 1; pIdx < item.parents.length; pIdx++) {
        const parentHash = item.parents[pIdx];
        const existingCol = lanes.findIndex((l) => l?.targetHash === parentHash);
        if (existingCol >= 0) {
          edges.push({
            d: makeLinePath(laneX(nodeCol), yMid, laneX(existingCol), yBot),
            color: lanes[existingCol]!.color,
            dashed: false,
          });
        } else {
          const branchCol = allocFreeSlot(lanes, nodeCol);
          const branchColor = pickColor();
          if (branchCol === lanes.length) {
            lanes.push({ targetHash: parentHash, color: branchColor, dashed: false });
          } else {
            lanes[branchCol] = {
              targetHash: parentHash,
              color: branchColor,
              dashed: false,
            };
          }
          edges.push({
            d: makeLinePath(laneX(nodeCol), yMid, laneX(branchCol), yBot),
            color: branchColor,
            dashed: false,
          });
        }
      }
    }

    while (lanes.length > 0 && lanes[lanes.length - 1] === null) {
      lanes.pop();
    }

    maxCols = Math.max(maxCols, lanes.length, nodeCol + 1);

    const isHead =
      !item.isWorktree &&
      (Boolean(headOid && item.hash === headOid) ||
        Boolean(item.commit?.refs.some((ref) => ref.kind === "head")));

    rows.push({
      rowIndex: r,
      isWorktree: item.isWorktree,
      virtualKind: item.virtualKind,
      isHead,
      isMerge: !item.isWorktree && item.parents.length > 1,
      isUnpushed: !item.isWorktree && unpushedSet.has(item.hash),
      col: nodeCol,
      cx: laneX(nodeCol),
      cy: yMid,
      color: nodeColor,
      worktreeCount: item.worktreeCount,
      commit: item.commit,
    });
  }

  const graphWidth = GIT_GRAPH_PAD_X * 2 + Math.max(1, maxCols - 1) * GIT_GRAPH_LANE_WIDTH + 6;
  const totalHeight = items.length * GIT_GRAPH_ROW_HEIGHT;

  return {
    rows,
    edges,
    maxCols,
    graphWidth,
    totalHeight,
  };
}
