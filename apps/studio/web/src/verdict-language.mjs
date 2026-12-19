/** Use an already available on-device model. Never initiate a download or a network request. */
export async function complete(instruction, data, signal) {
  const model = globalThis.LanguageModel;
  if (!model || await model.availability() !== "available" || signal.aborted) return null;
  const session = await model.create({ initialPrompts: [{ role: "system", content: instruction }], signal });
  try {
    return await session.prompt(data, {signal});
  } finally {
    session.destroy();
  }
}
