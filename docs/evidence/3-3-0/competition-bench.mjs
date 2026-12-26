import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { performance } from 'node:perf_hooks';

const [priorBin, nextBin, scratch, definition, officialLock] = process.argv.slice(2);
if (!scratch || Boolean(definition) !== Boolean(officialLock)) {
  throw new Error('Expected baseline, candidate, scratch, and optional official manifest and Cargo.lock.');
}
const official = definition ? await fs.readFile(definition, 'utf8') : '';
const lock = officialLock ? await fs.readFile(officialLock, 'utf8') : '';
if (official) {
  const edition = official.match(/^edition\s*=\s*"([^"]+)"/m)?.[1];
  assert.equal(edition, '2024');
}
const root = await fs.mkdtemp(path.join(path.resolve(scratch), 'competition-bench-'));
const rows = [];
const childEnv = { ...process.env };
delete childEnv.CARGO_TARGET_DIR;
delete childEnv.CARGO_BUILD_BUILD_DIR;
delete childEnv.RUSTUP_TOOLCHAIN;
childEnv.NO_COLOR = '1';

const samples = [
  ['3\n8 12 40\n', '2\n'],
  ['4\n5 6 8 10\n', '0\n'],
  ['6\n382253568 723152896 37802240 379425024 404894720 471526144\n', '8\n'],
];
const simpleSource = [
  'fn main() {',
  '    let input = std::io::read_to_string(std::io::stdin()).unwrap();',
  '    let answer = input.split_whitespace().skip(1)',
  '        .map(|x| x.parse::<u32>().unwrap().trailing_zeros()).min().unwrap();',
  '    println!("{answer}");',
  '}',
].join('\n') + '\n';
const officialSource = [
  'use ac_library::Dsu;',
  'use itertools::Itertools;',
  'use proconio::{fastout, input};',
  '#[fastout]',
  'fn main() {',
  '    input! { n: usize, a: [u32; n] }',
  '    assert!(Dsu::new(n).same(0, 0));',
  '    let values = a.iter().collect_vec();',
  '    println!("{}", values.iter().map(|x| x.trailing_zeros()).min().unwrap());',
  '}',
].join('\n') + '\n';

async function fixture(workspace, useOfficial) {
  const pkg = path.join(workspace, 'abc081');
  const cases = path.join(pkg, 'cases', 'b');
  await fs.mkdir(path.join(workspace, '.atc'), { recursive: true });
  await fs.mkdir(cases, { recursive: true });
  await fs.mkdir(path.join(pkg, 'src'), { recursive: true });
  await fs.writeFile(path.join(cases, 'problem.json'), JSON.stringify({
    contest: 'abc081', task: 'abc081_b', url: 'https://atcoder.jp/contests/abc081/tasks/abc081_b', samples: 3,
  }));
  for (const [index, [input, expected]] of samples.entries()) {
    await fs.writeFile(path.join(cases, `sample_${index + 1}.in`), input);
    await fs.writeFile(path.join(cases, `sample_${index + 1}.out`), expected);
  }
  const manifest = useOfficial
    ? official.replace(/^name = "main"$/m, 'name = "abc081"')
    : '[package]\nname = "abc081"\nversion = "0.0.0"\nedition = "2024"\n';
  const bin = '\n[[bin]]\nname = "b"\npath = "src/b.rs"\n';
  await fs.writeFile(path.join(pkg, 'Cargo.toml'), manifest + bin);
  if (useOfficial) {
    await fs.mkdir(path.join(pkg, '.cargo'));
    await fs.writeFile(path.join(pkg, '.cargo', 'config.toml'), '[build]\nrustflags = ["--cfg", "atcoder"]\n');
    await fs.writeFile(path.join(pkg, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.89.0"\nprofile = "minimal"\n');
    await fs.writeFile(path.join(pkg, 'Cargo.lock'), lock.replace(/^name = "main"$/m, 'name = "abc081"'));
  }
  const source = path.join(pkg, 'src', 'b.rs');
  await fs.writeFile(source, useOfficial ? officialSource : simpleSource);
  return { pkg, source };
}

async function measure(bin, cwd, args, expectCases) {
  const started = performance.now();
  let first = null;
  let output = '';
  let errors = '';
  const child = spawn(bin, args, { cwd, env: childEnv, stdio: ['ignore', 'pipe', 'pipe'] });
  child.stdout.setEncoding('utf8').on('data', data => {
    output += data;
    if (first === null && /(?:^|\n)PASS\s+abc081\/b\s+case\s+\d/i.test(output)) {
      first = performance.now() - started;
    }
  });
  child.stderr.setEncoding('utf8').on('data', data => { errors += data; });
  const code = await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', resolve);
  });
  assert.equal(code, 0, `${bin} ${args.join(' ')}: ${errors}\n${output}`);
  const whole = performance.now() - started;
  if (!expectCases) return { first, whole };
  const caseMs = [...output.matchAll(/(?:^|\n)PASS\s+abc081\/b\s+case\s+\d+[^\r\n]*?([\d.]+)ms/g)]
    .map(match => Number(match[1]));
  assert.equal(caseMs.length, 3, output);
  assert.notEqual(first, null, output);
  return { first, whole, caseMs };
}

async function scenario(version, bin, kind, trial) {
  const workspace = path.join(root, `${kind}-${trial}-${version}`);
  const { pkg, source } = await fixture(workspace, kind === 'official');
  const args = ['test', 'abc081/abc081_b'];
  const log = (phase, values) => {
    const row = { version, kind, trial, phase, ...values };
    rows.push(row);
    console.log(JSON.stringify(row));
  };
  log('cold', await measure(bin, pkg, args, true));
  log('warm', await measure(bin, pkg, args, true));
  if (!official) {
    // The fixture owns this workspace and the previous CLI has exited.
    // Do not read or log the contents of the bridge coordinates.
    await fs.unlink(path.join(workspace, '.atc', 'bridge.json'));
    log('warm-fresh-bridge', await measure(bin, pkg, args, true));
  }
  await fs.appendFile(source, '// changed before test\n');
  log('save', await measure(bin, pkg, args, true));
  if (official && version === 'candidate') {
    const prepared = await fixture(path.join(root, `${kind}-${trial}-prepared`), kind === 'official');
    log('prepare', await measure(bin, prepared.pkg, [...args, '--prepare'], false));
    log('prepared-first', await measure(bin, prepared.pkg, args, true));
    const detail = await measure(bin, prepared.pkg, [...args, '--json'], false);
    log('prepared-json', detail);
  }
}

console.log(JSON.stringify({ platform: process.platform, arch: process.arch, cpu: os.cpus()[0]?.model, node: process.version }));
for (const kind of official ? ['small', 'official'] : ['small']) {
  for (let trial = 1; trial <= 3; trial++) {
    const variants = [['baseline', priorBin], ['candidate', nextBin]];
    if (trial % 2 === 0) variants.reverse();
    for (const [version, bin] of variants) await scenario(version, path.resolve(bin), kind, trial);
  }
}
await fs.writeFile(path.join(path.resolve(scratch), 'measurements.json'), JSON.stringify(rows, null, 2));
