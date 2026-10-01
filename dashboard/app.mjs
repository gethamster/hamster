import { stages, initialState, advance, selectWork, setEnvironment } from './model.mjs';

let state = initialState();
let paused = false;
const $ = id => document.getElementById(id);
const subtitles = [
  'Adam · intent & planning', 'Horde · agent execution', 'Isolated build & test',
  'Evidence & promotion', 'Feedback & verification',
];
const icons = ['◇', '⌘', '▣', '↗', '◉'];
const details = [
  ['Shaping the next change', 'Discovery turns intent into a scoped plan with acceptance criteria.'],
  ['Implementation in progress', 'Horde coordinates agents and records evidence for the next handoff.'],
  ['Validating in isolation', 'The sandbox runs build and test checks before release evaluation.'],
  ['Evaluating release evidence', 'Releases evaluates verified commits and image digests for promotion.'],
  ['Closing the feedback loop', 'Signals observes the outcome and returns evidence to Discovery.'],
];

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function stageCard(name, index, selected) {
  const work = state.work.filter(item => item.stage === index);
  const blocked = work.some(item => item.blocked);
  const box = el('article', `stage${selected.stage === index ? ' selected' : ''}${blocked ? ' blocked' : ''}`);
  const top = el('div', 'stage-top');
  top.append(el('span', 'stage-icon', icons[index]),
    el('span', 'stage-state', blocked ? '● Gate pending' : '● Healthy'));
  const bottom = el('div', 'stage-bottom');
  bottom.append(el('span', 'stage-count', `${work.length} ${work.length === 1 ? 'item' : 'items'} in stage`));
  const particles = el('span', 'particles');
  work.forEach(item => particles.append(el('i', item.blocked ? 'blocked' : '')));
  bottom.append(particles);
  const subtitle = index === 2 && state.environment === 'local' ? 'Docker · local execution' : subtitles[index];
  box.append(top, el('h3', '', name), el('span', 'stage-sub', subtitle), bottom);
  return box;
}

function workRow(item) {
  const row = el('tr', item.id === state.selected ? 'selected' : '');
  const title = el('td');
  const button = el('button', 'work-button', item.title);
  button.type = 'button';
  button.dataset.workId = item.id;
  button.setAttribute('aria-pressed', String(item.id === state.selected));
  button.append(el('small', '', `${item.id} · ${item.owner}`));
  button.addEventListener('click', () => {
    state = selectWork(state, item.id);
    render();
  });
  title.append(button);
  const component = el('td');
  component.append(el('span', 'stage-pill', stages[item.stage]));
  const progress = el('td');
  const progressRow = el('div', 'progress-row');
  const track = el('div', 'progress-track');
  const fill = el('div', 'progress-fill');
  fill.style.width = `${item.progress}%`;
  track.append(fill);
  progressRow.append(track, el('span', '', `${item.progress}%`));
  progress.append(progressRow);
  const status = el('td');
  status.append(el('span', `status-pill${item.blocked ? ' blocked' : ''}`,
    item.blocked ? '● Gate pending' : '● In progress'));
  row.append(title, component, progress, status);
  return row;
}

function renderTrace(selected) {
  const steps = el('div', 'trace-steps');
  stages.forEach((name, index) => steps.append(el('span',
    `trace-step ${index < selected.stage ? 'done' : index === selected.stage ? 'current' : ''}`)));
  steps.setAttribute('aria-label', `Current stage: ${stages[selected.stage]}`);
  const current = el('div', 'trace-current');
  current.append(el('span', '', stages[selected.stage]), el('span', '', `${selected.progress}%`));
  const detail = el('div', 'trace-detail');
  detail.append(el('strong', '', selected.blocked ? 'Waiting for canary evidence' : details[selected.stage][0]),
    document.createTextNode(selected.blocked
      ? 'Promotion is held until a live tenant canary demonstrates readiness. A healthy rollout alone does not satisfy this gate.'
      : details[selected.stage][1]));
  $('trace').replaceChildren(el('div', 'trace-id', selected.id),
    el('h3', 'trace-title', selected.title), el('span', 'trace-owner', `Owner · ${selected.owner}`),
    steps, current, detail, el('div', 'trace-note', 'Synthetic trace · no production action is performed'));
}

function render() {
  const selected = state.work.find(item => item.id === state.selected);
  $('completed').replaceChildren(document.createTextNode(`${state.completed} `), el('small', '', 'this simulation'));
  const minutes = String(Math.floor(state.tick * 2 / 60)).padStart(2, '0');
  const seconds = String(state.tick * 2 % 60).padStart(2, '0');
  $('clock').textContent = `${paused ? 'Paused' : 'Updated just now'} · demo clock ${minutes}:${seconds}`;
  $('pipeline').replaceChildren(...stages.map((name, index) => stageCard(name, index, selected)));
  $('ax-status').textContent = state.environment === 'local' ? 'AX · deferred (Docker locally)' : 'AX · deferred cloud execution';
  const focusedId = document.activeElement?.dataset?.workId;
  $('work').replaceChildren(...state.work.map(workRow));
  if (focusedId) $('work').querySelector(`[data-work-id="${focusedId}"]`)?.focus({ preventScroll: true });
  renderTrace(selected);
  $('events').replaceChildren(...state.events.slice(0, 3).map(event => {
    const node = el('div', 'event');
    node.append(el('strong', '', event.message),
      el('span', '', `${event.component} · ${Math.max(0, (state.tick - event.tick) * 2)}s ago`));
    return node;
  }));
}

$('pause').addEventListener('click', () => {
  paused = !paused;
  $('pause').textContent = paused ? '▶ Resume' : 'Ⅱ Pause';
  $('pause').setAttribute('aria-pressed', String(paused));
  document.body.classList.toggle('paused', paused);
  document.querySelector('.system-status strong').textContent = paused ? 'Simulation paused' : 'Simulation running';
  render();
});
$('environment').addEventListener('change', event => {
  state = setEnvironment(state, event.target.value);
  render();
});
setInterval(() => {
  if (!paused) {
    state = advance(state);
    render();
  }
}, 2000);
render();
