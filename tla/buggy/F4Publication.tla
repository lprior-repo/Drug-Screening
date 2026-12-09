---- MODULE F4Publication ----
EXTENDS Naturals

\* Models src/f4_publication.rs: Publication::lock, publish, select, recover_interrupted_migration
VARIABLES
    destKind,      \* "None", "LegacyDir", "Symlink", "BrokenSymlink"
    destTarget,    \* 0 (none) or 1..3 (generation id)
    legacyExists,  \* BOOLEAN
    genCount,      \* 0..3
    publishedGens, \* subset of 1..3
    pc,            \* "Idle", "GenCreated", "FilesWritten", "LegacyMoved", "Renamed", "Synced"
    everHadBundle  \* BOOLEAN (once a bundle is visible, readers must always see a valid bundle)

vars == <<destKind, destTarget, legacyExists, genCount, publishedGens, pc, everHadBundle>>

Init ==
    /\ destKind = "LegacyDir"
    /\ destTarget = 0
    /\ legacyExists = FALSE
    /\ genCount = 0
    /\ publishedGens = {}
    /\ pc = "Idle"
    /\ everHadBundle = TRUE

CreateGen ==
    /\ pc = "Idle"
    /\ genCount < 2
    /\ genCount' = genCount + 1
    /\ pc' = "GenCreated"
    /\ UNCHANGED <<destKind, destTarget, legacyExists, publishedGens, everHadBundle>>

WriteFiles ==
    /\ pc = "GenCreated"
    /\ pc' = "FilesWritten"
    /\ UNCHANGED <<destKind, destTarget, legacyExists, genCount, publishedGens, everHadBundle>>

\* f4_publication.rs:116-118: write_new fails mid-bundle -> generation leaked, returns to Idle
WriteFilesFail ==
    /\ pc = "GenCreated"
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, legacyExists, genCount, publishedGens, everHadBundle>>

\* f4_publication.rs:170: fs::rename(&self.destination, &self.legacy)
MoveLegacy ==
    /\ pc = "FilesWritten"
    /\ destKind = "LegacyDir"
    /\ ~legacyExists
    /\ destKind' = "None"
    /\ legacyExists' = TRUE
    /\ pc' = "LegacyMoved"
    /\ UNCHANGED <<destTarget, genCount, publishedGens, everHadBundle>>

\* f4_publication.rs:172: fs::rename(&staging_alias, &self.destination)
RenameAlias ==
    /\ pc \in {"FilesWritten", "LegacyMoved"}
    /\ destKind /= "LegacyDir"
    /\ destKind' = "Symlink"
    /\ destTarget' = genCount
    /\ publishedGens' = publishedGens \cup {genCount}
    /\ pc' = "Renamed"
    /\ UNCHANGED <<legacyExists, genCount, everHadBundle>>

SyncOk ==
    /\ pc = "Renamed"
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, legacyExists, genCount, publishedGens, everHadBundle>>

Crash ==
    /\ pc \in {"GenCreated", "FilesWritten", "LegacyMoved", "Renamed"}
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, legacyExists, genCount, publishedGens, everHadBundle>>

Recover ==
    /\ pc = "Idle"
    /\ destKind = "None"
    /\ legacyExists
    /\ destKind' = "LegacyDir"
    /\ legacyExists' = FALSE
    /\ UNCHANGED <<destTarget, genCount, publishedGens, pc, everHadBundle>>

StutterAtLimit ==
    /\ pc = "Idle" /\ genCount = 2
    /\ UNCHANGED vars

Next ==
    \/ CreateGen \/ WriteFiles \/ WriteFilesFail \/ MoveLegacy
    \/ RenameAlias \/ SyncOk \/ Crash \/ Recover \/ StutterAtLimit

\* INVARIANT: Concurrent lock-free reader always sees a valid bundle once one existed
ReaderAlwaysSeesValidBundle ==
    everHadBundle => (destKind \in {"LegacyDir", "Symlink"})
====
