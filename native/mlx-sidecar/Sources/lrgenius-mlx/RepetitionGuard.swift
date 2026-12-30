/// Watches an answer token by token and says when it has started to loop.
///
/// A small model can fall into repeating the same few tokens, or the same list
/// item, until Max Tokens runs out: 1,987 tokens and 48 s for one photo with
/// Qwen3.5 9B, against about 200 tokens for a normal one. The answer is of no
/// use either way, so the photo is better given up early.
///
/// Swift twin of `server-rs/crates/lrg-llama/src/repetition.rs`, with the same
/// limits: change both together. What counts is deliberately narrow, a run of
/// tokens that repeats *exactly*, at least `minRepeats` times in a row, over at
/// least `minLoopTokens` tokens. Prose and keyword lists do not repeat that way.
struct RepetitionGuard {
    /// The longest repeated unit looked for, in tokens: a sentence or two.
    static let maxPeriod = 64
    /// How many times in a row the unit has to appear.
    static let minRepeats = 3
    /// The fewest tokens a loop has to cover before it counts.
    static let minLoopTokens = 48

    /// The last `maxPeriod` tokens, as a ring; `seen` counts all of them.
    private var recent = [Int](repeating: 0, count: maxPeriod)
    private var seen = 0
    /// `runs[p]`: consecutive tokens equal to the one `p` places back.
    private var runs = [Int](repeating: 0, count: maxPeriod + 1)

    /// Take the next token of the answer. True once the answer is looping.
    mutating func push(_ token: Int) -> Bool {
        var looping = false
        for period in 1..<(min(seen, Self.maxPeriod) + 1) {
            if recent[(seen - period) % Self.maxPeriod] == token {
                runs[period] += 1
            } else {
                runs[period] = 0
            }
            // The repetition covers the run plus the first copy of the unit.
            if runs[period] >= (Self.minRepeats - 1) * period
                && runs[period] + period >= Self.minLoopTokens
            {
                looping = true
            }
        }
        recent[seen % Self.maxPeriod] = token
        seen += 1
        return looping
    }
}
