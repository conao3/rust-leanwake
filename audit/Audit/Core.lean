import Leanassay
import Plausible
import LeanRustGen.Embed.leanwake.h44b452fcb7a7dad9.core

deriving instance Inhabited for core.Status, core.Entry, core.Row, core.Summary

instance : Plausible.Arbitrary core.Entry where
  arbitrary := do
    let path ← Plausible.Gen.elements ["A.lean", "B.lean"] (by decide)
    let key ← Plausible.Gen.elements ["k1", "k2"] (by decide)
    let heartbeats ← Plausible.Gen.elements [0, 1, 50, 100, 101, 103, 1000, 2001] (by decide)
    return { path, key, heartbeats }

#assay core.grows core.classify using
  core.grows_iff core.grows_lt core.grows_asymmetric
  core.classify_regressed core.classify_improved core.equal_unchanged
  core.swap_classification core.regression_monotone core.grows_thresholds
  core.regression_thresholds core.improvement_thresholds

#assay core.sameKey core.takeMatch core.matchRow core.matchEntries using
  core.sameKey_iff core.takeMatch_some core.takeMatch_none
  core.takeMatch_conservation core.matching_base_once core.matching_head_once
  core.matchEntries_row_sound

set_option assay.timeout 120000 in
#assay core.matchFiles
#assay core.addRow core.summarize core.failed
#assay core.exceedsAdded core.addedOver core.gateFailed using
  core.exceedsAdded_iff core.addedOver_none core.addedOver_monotone core.gate_iff
