// Opaline Fleet — the control tower inside the editor.
//
// Data plane: opaline serve (http://127.0.0.1:4701) — a read-only JSON
// snapshot of repos/workspaces/lanes/git state. The extension owns the
// server's lifecycle: if /health fails, it spawns `opaline serve` as a
// detached child and retries. serve itself exits quietly when another
// instance owns the port, so blind spawning is safe by design.

const vscode = require('vscode');
const http = require('http');
const { spawn } = require('child_process');

const SERVE_PORT = 4701;
const SERVE_BASE = `http://127.0.0.1:${SERVE_PORT}`;

function fetchJson(path) {
  return new Promise((resolve, reject) => {
    const req = http.get(`${SERVE_BASE}${path}`, { timeout: 1500 }, (res) => {
      let body = '';
      res.on('data', (chunk) => (body += chunk));
      res.on('end', () => {
        try {
          resolve(JSON.parse(body));
        } catch (e) {
          reject(new Error(`bad json: ${body.slice(0, 80)}`));
        }
      });
    });
    req.on('error', reject);
    req.on('timeout', () => {
      req.destroy();
      reject(new Error('timeout'));
    });
  });
}

// The serve binary resolution order mirrors the rest of opaline's
// discipline: explicit env, then PATH, then the well-known install
// location. The desktop app embeds opaline.exe beside itself in dev
// builds; production resolution lands wherever packaging puts it.
function resolveOpalineBin() {
  if (process.env.OPALINE_BIN) return process.env.OPALINE_BIN;
  // Same discipline as obscura/cqs: the well-known install location
  // beside the rest of opaline's external binaries, PATH as the fallback.
  const appdata = process.env.APPDATA;
  if (appdata) {
    const candidate = require('path').join(appdata, 'opaline', 'bin', 'opaline.exe');
    if (require('fs').existsSync(candidate)) return candidate;
  }
  return 'opaline';
}

let serveChild = null;

async function ensureServe() {
  try {
    const health = await fetchJson('/health');
    if (health && health.service === 'opaline-serve') return true;
  } catch (_) {}
  if (!serveChild) {
    try {
      serveChild = spawn(resolveOpalineBin(), ['serve', '--port', String(SERVE_PORT)], {
        detached: true,
        stdio: 'ignore',
        windowsHide: true,
      });
      serveChild.unref();
      serveChild.on('exit', () => (serveChild = null));
    } catch (_) {
      return false;
    }
  }
  // The freshly spawned server needs a beat to bind; poll briefly.
  for (let i = 0; i < 20; i++) {
    await new Promise((r) => setTimeout(r, 150));
    try {
      const health = await fetchJson('/health');
      if (health && health.service === 'opaline-serve') return true;
    } catch (_) {}
  }
  return false;
}

class FleetProvider {
  constructor() {
    this._onDidChangeTreeData = new vscode.EventEmitter();
    this.onDidChangeTreeData = this._onDidChangeTreeData.event;
    this.snapshot = null;
    this.error = null;
  }

  refresh() {
    this._onDidChangeTreeData.fire();
  }

  async getChildren(element) {
    const ok = await ensureServe();
    if (!ok) {
      this.error = 'opaline serve unreachable';
      return [new InfoItem('opaline serve unreachable', 'is opaline installed?')];
    }
    try {
      this.snapshot = await fetchJson('/api/fleet');
      this.error = null;
    } catch (e) {
      this.error = String(e);
      return [new InfoItem('fleet fetch failed', String(e))];
    }
    if (!element) {
      // Root: one node per repo that has workspaces, plus lanes as the
      // first grouping when a repo carries several lanes — but the honest
      // v1 grouping is repo → workspace, lanes shown as item state.
      const repos = new Map();
      for (const w of this.snapshot.workspaces) {
        if (!repos.has(w.repo)) repos.set(w.repo, []);
        repos.get(w.repo).push(w);
      }
      if (repos.size === 0) {
        return [new InfoItem('fleet empty', 'opaline repo add <path> to begin')];
      }
      return [...repos.keys()].sort().map((name) => new RepoItem(name, repos.get(name)));
    }
    if (element instanceof RepoItem) {
      return element.workspaces.map((w) => new WorkspaceItem(w));
    }
    return [];
  }

  getTreeItem(element) {
    return element;
  }
}

class InfoItem extends vscode.TreeItem {
  constructor(label, detail) {
    super(label, vscode.TreeItemCollapsibleState.None);
    this.description = detail;
    this.contextValue = 'info';
  }
}

class RepoItem extends vscode.TreeItem {
  constructor(name, workspaces) {
    super(name, vscode.TreeItemCollapsibleState.Expanded);
    this.workspaces = workspaces;
    this.contextValue = 'repo';
    this.iconPath = new vscode.ThemeIcon('repo');
    const active = workspaces.filter((w) => !w.archived).length;
    this.description = `${active} workspace${active === 1 ? '' : 's'}`;
  }
}

const LANE_ICONS = {
  'in-progress': 'sync~spin',
  review: 'eye',
  done: 'check',
  backlog: 'inbox',
  canceled: 'circle-slash',
};

class WorkspaceItem extends vscode.TreeItem {
  constructor(w) {
    super(w.name, vscode.TreeItemCollapsibleState.None);
    this.workspace = w;
    this.contextValue = 'workspace';
    const bits = [];
    if (w.archived) bits.push('archived');
    if (w.dirty) bits.push('dirty');
    if (w.ahead) bits.push(`↑${w.ahead}`);
    if (w.behind) bits.push(`↓${w.behind}`);
    this.description = [w.lane, w.branch, ...bits].filter(Boolean).join(' · ');
    this.iconPath = new vscode.ThemeIcon(LANE_ICONS[w.lane] || 'circle-outline');
    this.tooltip = `${w.address}\n${w.path}\nstatus: ${w.status}`;
    this.command = {
      command: 'opaline.fleet.openWorkspace',
      title: 'Open Workspace',
      arguments: [w],
    };
  }
}

function activate(context) {
  const evidencePath = (process.env.USERPROFILE || process.env.HOME) + '/opaline-ext-evidence.json';
  const writeEvidence = (extra) => {
    try {
      require('fs').writeFileSync(evidencePath, JSON.stringify({
        activated: true, time: new Date().toISOString(), ...extra,
      }, null, 2));
    } catch (_) {}
  };
  const provider = new FleetProvider();
  vscode.window.registerTreeDataProvider('opaline.fleetTree', provider);

  context.subscriptions.push(
    vscode.commands.registerCommand('opaline.fleet.refresh', () => provider.refresh()),
    vscode.commands.registerCommand('opaline.fleet.openWorkspace', async (w) => {
      if (!w || !w.path) return;
      const uri = vscode.Uri.file(w.path);
      await vscode.commands.executeCommand('vscode.openFolder', uri, { forceReuseWindow: true });
    }),
    vscode.commands.registerCommand('opaline.fleet.openInNewWindow', async (w) => {
      if (!w || !w.path) return;
      const uri = vscode.Uri.file(w.path);
      await vscode.commands.executeCommand('vscode.openFolder', uri, { forceNewWindow: true });
    })
  );

  // Live-ish: poll on a slow cadence. The fleet changes through other
  // processes (CLI, desktop), and a tree that requires manual refresh is
  // a tree nobody trusts. Thirty seconds is cheap: one small JSON read.
  const timer = setInterval(() => provider.refresh(), 30_000);
  context.subscriptions.push({ dispose: () => clearInterval(timer) });

  // First data-plane probe doubles as activation evidence — the file
  // carries whether the fleet was actually reachable, because an
  // extension that activated but cannot reach the API is indistinguishable
  // from a dead one when looking at the editor.
  (async () => {
    try {
      const ok = await ensureServe();
      if (ok) {
        const snap = await fetchJson('/api/fleet');
        writeEvidence({ serveReachable: true, repos: snap.repos.length, workspaces: snap.workspaces.length });
      } else {
        writeEvidence({ serveReachable: false });
      }
    } catch (e) {
      writeEvidence({ serveReachable: false, error: String(e) });
    }
  })();
}

function deactivate() {}

module.exports = { activate, deactivate };
