export type DiffLine = {
  kind: "same" | "add" | "del";
  oldLine?: number;
  newLine?: number;
  text: string;
};

export type DiffDisplayRow =
  | DiffLine
  | { kind: "hunk"; omitted: number };

const MAX_LCS_CELLS = 250_000;

function splitLines(text: string): string[] {
  if (text === "") return [];
  return text.replace(/\r\n/g, "\n").split("\n");
}

export function computeLineDiff(before: string, after: string): DiffLine[] {
  const a = splitLines(before);
  const b = splitLines(after);

  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix++;
  }

  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const out: DiffLine[] = [];
  for (let i = 0; i < prefix; i++) {
    out.push({ kind: "same", oldLine: i + 1, newLine: i + 1, text: a[i] });
  }

  const midA = a.slice(prefix, a.length - suffix);
  const midB = b.slice(prefix, b.length - suffix);
  const m = midA.length;
  const n = midB.length;

  if (m === 0 && n === 0) {
    return out;
  }

  if (m * n > MAX_LCS_CELLS) {
    for (let i = 0; i < m; i++) {
      out.push({ kind: "del", oldLine: prefix + i + 1, text: midA[i] });
    }
    for (let j = 0; j < n; j++) {
      out.push({ kind: "add", newLine: prefix + j + 1, text: midB[j] });
    }
  } else {
    const dp = Array.from({ length: m + 1 }, () => new Uint32Array(n + 1));
    for (let i = m - 1; i >= 0; i--) {
      for (let j = n - 1; j >= 0; j--) {
        dp[i][j] =
          midA[i] === midB[j]
            ? dp[i + 1][j + 1] + 1
            : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (midA[i] === midB[j]) {
        out.push({
          kind: "same",
          oldLine: prefix + i + 1,
          newLine: prefix + j + 1,
          text: midA[i],
        });
        i++;
        j++;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) {
        out.push({ kind: "del", oldLine: prefix + i + 1, text: midA[i] });
        i++;
      } else {
        out.push({ kind: "add", newLine: prefix + j + 1, text: midB[j] });
        j++;
      }
    }
    while (i < m) {
      out.push({ kind: "del", oldLine: prefix + i + 1, text: midA[i] });
      i++;
    }
    while (j < n) {
      out.push({ kind: "add", newLine: prefix + j + 1, text: midB[j] });
      j++;
    }
  }

  for (let k = 0; k < suffix; k++) {
    const oldIdx = a.length - suffix + k;
    const newIdx = b.length - suffix + k;
    out.push({
      kind: "same",
      oldLine: oldIdx + 1,
      newLine: newIdx + 1,
      text: a[oldIdx],
    });
  }

  return out;
}

export function collapseDiffContext(
  lines: DiffLine[],
  context = 3,
): DiffDisplayRow[] {
  const changed = new Array<boolean>(lines.length).fill(false);
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].kind !== "same") {
      const start = Math.max(0, i - context);
      const end = Math.min(lines.length - 1, i + context);
      for (let k = start; k <= end; k++) {
        changed[k] = true;
      }
    }
  }
  if (!changed.some(Boolean)) {
    return lines.slice(0, 20);
  }
  const rows: DiffDisplayRow[] = [];
  let omitted = 0;
  for (let i = 0; i < lines.length; i++) {
    if (changed[i]) {
      if (omitted > 0) {
        rows.push({ kind: "hunk", omitted });
        omitted = 0;
      }
      rows.push(lines[i]);
    } else {
      omitted++;
    }
  }
  if (omitted > 0) {
    rows.push({ kind: "hunk", omitted });
  }
  return rows;
}
