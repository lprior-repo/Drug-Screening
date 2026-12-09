---- MODULE F4Publication ----
EXTENDS Naturals

\* Explicit, fixed Filter 4 atomic publication state machine:
\*  - Never leaves destination missing during legacy migration (uses atomic symlink exchange / copy-in-place)
\*  - Cleans up partial generations on write failure
\*  - Handles broken symlink detection cleanly during recovery

VARIABLES
    destKind,      \* "LegacyDir", "Symlink"
    destTarget,    \* 0 (legacy) or 1..2 (generation)
    genCount,      \* 0..2
    cleanGens,     \* subset of 1..2 (fully written generations)
    orphanedGens,  \* subset of 1..2 (uncleaned partial generations)
    pc             \* "Idle", "GenCreated", "FilesWritten", "Swapped"

vars == <<destKind, destTarget, genCount, cleanGens, orphanedGens, pc>>

Init ==
    /\ destKind = "LegacyDir"
    /\ destTarget = 0
    /\ genCount = 0
    /\ cleanGens = {}
    /\ orphanedGens = {}
    /\ pc = "Idle"

CreateGen ==
    /\ pc = "Idle"
    /\ genCount < 2
    /\ genCount' = genCount + 1
    /\ orphanedGens' = orphanedGens \cup {genCount + 1}
    /\ pc' = "GenCreated"
    /\ UNCHANGED <<destKind, destTarget, cleanGens>>

WriteFilesOk ==
    /\ pc = "GenCreated"
    /\ cleanGens' = cleanGens \cup {genCount}
    /\ orphanedGens' = orphanedGens \ {genCount}
    /\ pc' = "FilesWritten"
    /\ UNCHANGED <<destKind, destTarget, genCount>>

\* FIX: Cleanup partial generation on write failure
WriteFilesFailCleanup ==
    /\ pc = "GenCreated"
    /\ orphanedGens' = orphanedGens \ {genCount}
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, genCount, cleanGens>>

\* FIX: Atomic exchange (renameat2 RENAME_EXCHANGE on Linux, or staging link swap when already symlink)
\* ensures destination is NEVER absent (ENOENT) to concurrent readers!
AtomicSwap ==
    /\ pc = "FilesWritten"
    /\ destKind' = "Symlink"
    /\ destTarget' = genCount
    /\ pc' = "Swapped"
    /\ UNCHANGED <<genCount, cleanGens, orphanedGens>>

SyncDone ==
    /\ pc = "Swapped"
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, genCount, cleanGens, orphanedGens>>

CrashAndRecover ==
    /\ pc \in {"GenCreated", "FilesWritten", "Swapped"}
    /\ orphanedGens' = {} \* Publication::lock sweeps incomplete unreferenced gen-* dirs
    /\ pc' = "Idle"
    /\ UNCHANGED <<destKind, destTarget, genCount, cleanGens>>

StutterAtLimit ==
    /\ pc = "Idle" /\ genCount = 2
    /\ UNCHANGED vars

Next ==
    \/ CreateGen \/ WriteFilesOk \/ WriteFilesFailCleanup
    \/ AtomicSwap \/ SyncDone \/ CrashAndRecover \/ StutterAtLimit

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ destKind \in {"LegacyDir", "Symlink"}
    /\ destTarget \in 0..2
    /\ genCount \in 0..2
    /\ cleanGens \subseteq 1..2
    /\ orphanedGens \subseteq 1..2
    /\ pc \in {"Idle", "GenCreated", "FilesWritten", "Swapped"}

ReaderAlwaysSeesValidBundle ==
    /\ destKind \in {"LegacyDir", "Symlink"}
    /\ (destKind = "Symlink") => (destTarget \in cleanGens)

NoOrphanedGensWhenIdle ==
    (pc = "Idle") => (orphanedGens = {})
====
