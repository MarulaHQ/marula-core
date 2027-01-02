-- Workflow step recovery continuation (issue #559 review).
--
-- The executor records a step row before it checkpoints the run cursor. A
-- crash between those two writes replays the step. This column stores the
-- exact continuation the step produced: the fired edge outcome and next step
-- index for a continuing step, or the full parked cursor for a waiting step.
-- Recovery restores it instead of inferring control flow or re-running a
-- side effect. Additive nullable column; existing rows keep NULL.

ALTER TABLE workflow_run_steps
  ADD COLUMN recovery jsonb
    CHECK (recovery IS NULL OR jsonb_typeof(recovery) = 'object');
