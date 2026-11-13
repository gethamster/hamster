-- A delivery thread that failed before Studio typed model refusals stored the agent's
-- message after "Delivery execution failed: ", and stopping it copied that line after
-- " Last progress: ". The message can quote a provider. Keep it only when it is exactly one
-- of Studio's own sentences (`ModelRefusal::ALL` and `ModelRefusal::EARLIER_SENTENCES` at
-- this release); otherwise store the fixed line, as Studio writes today.
-- Bounded: at most one `team_work` row per failed or stopped thread.
UPDATE team_work
SET progress = left(progress, strpos(progress, 'Delivery execution failed: ') - 1)
    || 'Delivery execution failed.'
WHERE (
        progress LIKE 'Delivery execution failed: %'
        OR progress LIKE '% Last progress: Delivery execution failed: %'
    )
    AND substr(
        progress,
        strpos(progress, 'Delivery execution failed: ') + length('Delivery execution failed: ')
    ) <> ALL (ARRAY[
    'The hosted model isn’t enrolled on this installation. Ask the people who run this Studio installation to enroll it.',
    'This installation''s hosted model transport does not support the selected provider yet.',
    'Your provider is connected, but this installation isn’t set up to use personal API keys. Ask the people who run this Studio installation to set that up.',
    'This organization has no AI model selected. Ask the people who run this Studio installation.',
    'Studio can’t use this organization’s AI model connection. Ask the people who run this Studio installation.',
    'This conversation has used its model allowance for now. Try again later.',
    'This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this Studio installation to raise it.',
    'This message and the conversation before it are too large for one model call.',
    'The hosted model budget is exhausted.',
    'The model call or byte budget is exhausted.',
    'This organization has no hosted model turned on. Ask your Supabuild administrator to turn one on.',
    'This installation used its model budget. Ask an administrator to raise the budget.',
    'Studio can’t add this organization’s AI model connection. Ask your instance operator.'
    ]);
