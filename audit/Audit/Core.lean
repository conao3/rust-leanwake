import Leanassay
import LeanRustGen.Embed.leanwake.h44b452fcb7a7dad9.core

deriving instance Inhabited for core.Summary

set_option assay.timeout 120000 in
#assay core.matchFiles
#assay core.summarize
#assay core.failed
