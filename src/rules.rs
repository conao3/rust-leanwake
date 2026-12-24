leanfran::lean! {
    #[lean(imports = ["Std"])]
    pub mod core;
    r#"
    inductive Status where
      | regressed | improved | unchanged | added | removed
      deriving DecidableEq, Repr

    def grows (base head absolute relative : Nat) : Bool :=
      decide (absolute < head - base ∧ base * relative < (head - base) * 100)

    def classify (base head absolute relative : Nat) : Status :=
      if grows base head absolute relative then .regressed
      else if grows head base absolute relative then .improved
      else .unchanged

    def reverseStatus : Status → Status
      | .regressed => .improved
      | .improved => .regressed
      | .unchanged => .unchanged
      | .added => .removed
      | .removed => .added

    theorem grows_iff (b h a r : Nat) :
        grows b h a r = true ↔ a < h - b ∧ b * r < (h - b) * 100 := by
      simp [grows]

    theorem grows_lt {b h a r : Nat} (hyp : grows b h a r = true) : b < h := by
      simp only [grows, decide_eq_true_eq] at hyp
      omega

    theorem grows_asymmetric {b h a r : Nat} (hyp : grows b h a r = true) :
        grows h b a r = false := by
      have lt := grows_lt hyp
      simp [grows, Nat.sub_eq_zero_of_le (Nat.le_of_lt lt)]

    theorem classify_regressed (b h a r : Nat) :
        classify b h a r = .regressed ↔ grows b h a r = true := by
      unfold classify
      split <;> simp_all
      split <;> simp_all

    theorem classify_improved (b h a r : Nat) :
        classify b h a r = .improved ↔ grows h b a r = true := by
      unfold classify
      split
      · have := grows_asymmetric ‹grows b h a r = true›
        simp_all
      · split <;> simp_all

    theorem equal_unchanged (b a r : Nat) : classify b b a r = .unchanged := by
      simp [classify, grows]

    theorem swap_classification (b h a r : Nat) :
        classify h b a r = reverseStatus (classify b h a r) := by
      by_cases forward : grows b h a r = true
      · have backward := grows_asymmetric forward
        simp [classify, forward, backward, reverseStatus]
      · by_cases backward : grows h b a r = true
        · simp [classify, forward, backward, reverseStatus]
        · simp [classify, forward, backward, reverseStatus]

    theorem regression_monotone {b h h' a r : Nat}
        (hyp : classify b h a r = .regressed) (increase : h ≤ h') :
        classify b h' a r = .regressed := by
      rw [classify_regressed] at hyp ⊢
      simp only [grows, decide_eq_true_eq] at hyp ⊢
      have mul := Nat.mul_le_mul_right 100 (Nat.sub_le_sub_right increase b)
      omega

    theorem grows_thresholds {b h a a' r r' : Nat}
        (ha : a ≤ a') (hr : r ≤ r') (hyp : grows b h a' r' = true) :
        grows b h a r = true := by
      simp only [grows, decide_eq_true_eq] at hyp ⊢
      have mul := Nat.mul_le_mul_left b hr
      omega

    theorem regression_thresholds {b h a a' r r' : Nat}
        (ha : a ≤ a') (hr : r ≤ r') (hyp : classify b h a' r' = .regressed) :
        classify b h a r = .regressed := by
      rw [classify_regressed] at hyp ⊢
      exact grows_thresholds ha hr hyp

    theorem improvement_thresholds {b h a a' r r' : Nat}
        (ha : a ≤ a') (hr : r ≤ r') (hyp : classify b h a' r' = .improved) :
        classify b h a r = .improved := by
      rw [classify_improved] at hyp ⊢
      exact grows_thresholds ha hr hyp

    structure Entry where
      path : String
      key : String
      heartbeats : Nat
      deriving DecidableEq, Repr

    def sameKey (a b : Entry) : Bool := a.path == b.path && a.key == b.key

    theorem sameKey_iff (a b : Entry) :
        sameKey a b = true ↔ a.path = b.path ∧ a.key = b.key := by
      simp [sameKey]

    def takeMatch (base : Entry) : List Entry → Option Entry × List Entry
      | [] => (none, [])
      | h :: hs =>
        if sameKey base h then (some h, hs)
        else let (found, rest) := takeMatch base hs
             (found, h :: rest)

    structure Row where
      base : Option Entry
      head : Option Entry
      status : Status
      deriving DecidableEq, Repr

    def matchRow (base : Entry) (head : Option Entry) (a r : Nat) : Row :=
      ⟨some base, head, match head with
        | some h => classify base.heartbeats h.heartbeats a r
        | none => .removed⟩

    def matchEntries : List Entry → List Entry → Nat → Nat → List Row
      | [], hs, _, _ => hs.map (fun h => ⟨none, some h, .added⟩)
      | b :: bs, hs, a, r =>
        let (found, rest) := takeMatch b hs
        matchRow b found a r :: matchEntries bs rest a r

    theorem takeMatch_some {b h : Entry} {hs : List Entry}
        (hyp : (takeMatch b hs).1 = some h) : sameKey b h = true := by
      induction hs with
      | nil => simp [takeMatch] at hyp
      | cons x xs ih =>
        simp only [takeMatch] at hyp
        split at hyp
        case isTrue eq =>
          cases hyp
          exact eq
        case isFalse _ =>
          cases result : takeMatch b xs with
          | mk found rest =>
            exact ih (by simpa [result] using hyp)

    theorem takeMatch_none {b : Entry} {hs : List Entry}
        (hyp : (takeMatch b hs).1 = none) : ∀ h ∈ hs, sameKey b h = false := by
      induction hs with
      | nil =>
        intro _ mem
        cases mem
      | cons x xs ih =>
        simp only [takeMatch] at hyp
        split at hyp
        case isTrue _ => simp at hyp
        case isFalse neq =>
          cases result : takeMatch b xs with
          | mk found rest =>
            intro h mem
            cases List.mem_cons.mp mem with
            | inl eq =>
              subst eq
              exact Bool.eq_false_iff.mpr neq
            | inr tail =>
              exact ih (by simpa [result] using hyp) h tail

    theorem takeMatch_conservation (b : Entry) (hs : List Entry) :
        ((takeMatch b hs).1.toList ++ (takeMatch b hs).2).Perm hs := by
      induction hs with
      | nil => simp [takeMatch]
      | cons h hs ih =>
        simp only [takeMatch]
        split
        · simp
        · cases result : takeMatch b hs with
          | mk found rest =>
            simp only [result] at ih ⊢
            exact (List.perm_middle).trans (ih.cons h)

    theorem matching_base_once (bs hs : List Entry) (a r : Nat) :
        (matchEntries bs hs a r).filterMap Row.base = bs := by
      induction bs generalizing hs with
      | nil => simp [matchEntries, List.filterMap_map, Function.comp_def]
      | cons b bs ih =>
        simp [matchEntries, matchRow, ih]

    theorem matching_head_once (bs hs : List Entry) (a r : Nat) :
        ((matchEntries bs hs a r).filterMap Row.head).Perm hs := by
      induction bs generalizing hs with
      | nil => simp [matchEntries, List.filterMap_map, Function.comp_def]
      | cons b bs ih =>
        have conservation := takeMatch_conservation b hs
        cases result : takeMatch b hs with
        | mk found rest =>
          simp only [result] at conservation
          simp only [matchEntries, result, matchRow, List.filterMap_cons]
          cases found with
          | none => exact (ih rest).trans conservation
          | some h => exact ((ih rest).cons h).trans conservation

    theorem matchEntries_row_sound (bs hs : List Entry) (a r : Nat) :
        ∀ row ∈ matchEntries bs hs a r,
          match row with
          | ⟨none, none, _⟩ => False
          | ⟨some b, some h, s⟩ =>
            sameKey b h = true ∧ s = classify b.heartbeats h.heartbeats a r
          | ⟨some _, none, s⟩ => s = .removed
          | ⟨none, some _, s⟩ => s = .added := by
      induction bs generalizing hs with
      | nil =>
        intro row mem
        simp only [matchEntries, List.mem_map] at mem
        rcases mem with ⟨h, _, rfl⟩
        rfl
      | cons b bs ih =>
        intro row mem
        simp only [matchEntries, List.mem_cons] at mem
        cases result : takeMatch b hs with
        | mk found rest =>
          rw [result] at mem
          cases mem with
          | inl eq =>
            subst eq
            cases found with
            | none => rfl
            | some h =>
              have eq_some : (takeMatch b hs).1 = some h := by simp [result]
              exact ⟨takeMatch_some eq_some, rfl⟩
          | inr tail =>
            exact ih rest row tail

    def matchFiles (files : List (List Entry × List Entry)) (a r : Nat) : List Row :=
      files.flatMap (fun (bs, hs) => matchEntries bs hs a r)

    theorem matching_files_base_once (files : List (List Entry × List Entry)) (a r : Nat) :
        (matchFiles files a r).filterMap Row.base = files.flatMap Prod.fst := by
      induction files with
      | nil => rfl
      | cons file files ih =>
        simp [matchFiles, List.filterMap_append, matching_base_once] at ih ⊢
        exact ih

    theorem matching_files_head_once (files : List (List Entry × List Entry)) (a r : Nat) :
        ((matchFiles files a r).filterMap Row.head).Perm (files.flatMap Prod.snd) := by
      induction files with
      | nil => exact List.Perm.refl []
      | cons file files ih =>
        simpa only [matchFiles, List.flatMap_cons, List.filterMap_append] using
          (matching_head_once file.1 file.2 a r).append ih

    theorem matchFiles_row_sound (files : List (List Entry × List Entry)) (a r : Nat) :
        ∀ row ∈ matchFiles files a r,
          match row with
          | ⟨none, none, _⟩ => False
          | ⟨some b, some h, s⟩ =>
            sameKey b h = true ∧ s = classify b.heartbeats h.heartbeats a r
          | ⟨some _, none, s⟩ => s = .removed
          | ⟨none, some _, s⟩ => s = .added := by
      intro row mem
      simp only [matchFiles, List.mem_flatMap] at mem
      rcases mem with ⟨⟨bs, hs⟩, _, row_mem⟩
      exact matchEntries_row_sound bs hs a r row row_mem

    structure Summary where
      regressed : Nat := 0
      improved : Nat := 0
      unchanged : Nat := 0
      added : Nat := 0
      removed : Nat := 0
      baseHeartbeats : Nat := 0
      headHeartbeats : Nat := 0
      deriving DecidableEq, Repr

    def entryHeartbeats (e : Option Entry) : Nat :=
      match e with
      | none => 0
      | some e => e.heartbeats

    def addRow (s : Summary) (row : Row) : Summary :=
        { regressed := s.regressed + if row.status == .regressed then 1 else 0
          improved := s.improved + if row.status == .improved then 1 else 0
          unchanged := s.unchanged + if row.status == .unchanged then 1 else 0
          added := s.added + if row.status == .added then 1 else 0
          removed := s.removed + if row.status == .removed then 1 else 0
          baseHeartbeats := s.baseHeartbeats + entryHeartbeats row.base
          headHeartbeats := s.headHeartbeats + entryHeartbeats row.head }

    def summarize (rows : List Row) : Summary := rows.foldl addRow {}

    def failed (s : Summary) : Bool := 0 < s.regressed

    def exceedsAdded (limit : Option Nat) (row : Row) : Bool :=
      match limit, row.status, row.head with
      | some limit, .added, some head => decide (limit < head.heartbeats)
      | _, _, _ => false

    def addedOver (rows : List Row) (limit : Option Nat) : Nat :=
      (rows.filter (exceedsAdded limit)).length

    def gateFailed (s : Summary) (over : Nat) : Bool := failed s || decide (0 < over)

    theorem summary_acc_regressed (rows : List Row) (s : Summary) :
        (rows.foldl addRow s).regressed =
          s.regressed + (rows.filter (·.status == .regressed)).length := by
      induction rows generalizing s with
      | nil => rfl
      | cons row rows ih =>
        simp only [List.foldl_cons, ih, addRow, List.filter_cons]
        split <;> simp_all <;> omega

    theorem summary_regressed (rows : List Row) :
        (summarize rows).regressed = (rows.filter (·.status == .regressed)).length := by
      simpa [summarize] using summary_acc_regressed rows {}

    theorem failure_iff_regression (rows : List Row) :
        failed (summarize rows) = true ↔ ∃ row ∈ rows, row.status = .regressed := by
      simp [failed, summary_regressed, List.length_pos_iff, List.filter_eq_nil_iff]

    theorem exceedsAdded_iff (limit : Option Nat) (row : Row) :
        exceedsAdded limit row = true ↔
          row.status = .added ∧ ∃ l ∈ limit, ∃ h ∈ row.head, l < h.heartbeats := by
      rcases row with ⟨base, head, status⟩
      cases limit <;> cases status <;> cases head <;> simp [exceedsAdded]

    theorem addedOver_none (rows : List Row) : addedOver rows none = 0 := by
      simp [addedOver, exceedsAdded]

    theorem addedOver_monotone (rows : List Row) {l l' : Nat} (loosen : l ≤ l') :
        addedOver rows (some l') ≤ addedOver rows (some l) := by
      induction rows with
      | nil => simp [addedOver]
      | cons row rows ih =>
        have step : exceedsAdded (some l') row = true → exceedsAdded (some l) row = true := by
          simp only [exceedsAdded_iff]
          rintro ⟨added, _, eq, h, head, lt⟩
          cases eq
          exact ⟨added, l, rfl, h, head, Nat.lt_of_le_of_lt loosen lt⟩
        simp only [addedOver, List.filter_cons] at ih ⊢
        cases strict : exceedsAdded (some l') row <;>
          cases loose : exceedsAdded (some l) row <;> simp_all <;> omega

    theorem gate_iff (rows : List Row) (limit : Option Nat) :
        gateFailed (summarize rows) (addedOver rows limit) = true ↔
          (∃ row ∈ rows, row.status = .regressed) ∨
          ∃ row ∈ rows, exceedsAdded limit row = true := by
      simp [gateFailed, failure_iff_regression, addedOver, List.length_pos_iff,
        List.filter_eq_nil_iff]

    theorem summary_acc_counts (rows : List Row) (s : Summary) :
        (rows.foldl addRow s).improved =
          s.improved + (rows.filter (·.status == .improved)).length ∧
        (rows.foldl addRow s).unchanged =
          s.unchanged + (rows.filter (·.status == .unchanged)).length ∧
        (rows.foldl addRow s).added =
          s.added + (rows.filter (·.status == .added)).length ∧
        (rows.foldl addRow s).removed =
          s.removed + (rows.filter (·.status == .removed)).length := by
      induction rows generalizing s with
      | nil => simp
      | cons row rows ih =>
        have step := ih (addRow s row)
        cases status : row.status <;>
          simpa [List.foldl_cons, List.filter_cons, addRow, status, Nat.add_assoc, Nat.add_comm] using step

    theorem summary_counts (rows : List Row) :
        (summarize rows).improved = (rows.filter (·.status == .improved)).length ∧
        (summarize rows).unchanged = (rows.filter (·.status == .unchanged)).length ∧
        (summarize rows).added = (rows.filter (·.status == .added)).length ∧
        (summarize rows).removed = (rows.filter (·.status == .removed)).length := by
      simpa [summarize] using summary_acc_counts rows {}

    theorem summary_acc_heartbeats (rows : List Row) (s : Summary) :
        (rows.foldl addRow s).baseHeartbeats =
          s.baseHeartbeats + ((rows.filterMap Row.base).map Entry.heartbeats).sum ∧
        (rows.foldl addRow s).headHeartbeats =
          s.headHeartbeats + ((rows.filterMap Row.head).map Entry.heartbeats).sum := by
      induction rows generalizing s with
      | nil => simp
      | cons row rows ih =>
        have step := ih (addRow s row)
        cases base : row.base <;> cases head : row.head <;>
          simpa [List.foldl_cons, List.filterMap_cons, addRow, entryHeartbeats,
            base, head, Nat.add_assoc] using step

    theorem summary_heartbeats (rows : List Row) :
        (summarize rows).baseHeartbeats =
          ((rows.filterMap Row.base).map Entry.heartbeats).sum ∧
        (summarize rows).headHeartbeats =
          ((rows.filterMap Row.head).map Entry.heartbeats).sum := by
      simpa [summarize] using summary_acc_heartbeats rows {}
    "#
}
