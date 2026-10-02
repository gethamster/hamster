export const threadCommands = [
  { command: '/goal', label: 'Goal', threadKind: 'goal' },
  { command: '/initiative', label: 'Initiative', threadKind: 'initiative' },
  { command: '/brief', label: 'Brief', threadKind: 'work' },
];
export function matchingThreadCommands(value) {
  return /^\/\w*$/.test(value) ? threadCommands.filter(item => item.command.startsWith(value.toLowerCase())) : [];
}
export function parseThreadCommand(value) {
  const text = value.trim();
  const command = text.startsWith('/') ? text.split(/\s/)[0].toLowerCase() : null;
  const choice = threadCommands.find(item => item.command === command);
  if (command && !choice) throw new Error('Choose /goal, /initiative, or /brief.');
  const idea = choice ? text.slice(command.length).trim() : text;
  if (!idea) throw new Error('Describe what you want to work on.');
  return { threadKind: choice?.threadKind || 'work', idea };
}
