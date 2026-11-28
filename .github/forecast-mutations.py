# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Temporary, for #379: each mutation undoes one behaviour; the test written
# for it must then fail (a test failure, not a build error). Run by
# .github/workflows/forecast-bench.yml; taken out with it.
import subprocess
import sys

MUTATIONS = [
    # (name, file, original, mutated, package, test filter)
    ("the present's tiles are not the views ahead's",
     "crates/tuile-core/src/traversal.rs",
     "tiles.retain(|t| !chosen.contains(&t.tile));",
     "tiles.retain(|_| true);",
     "tuile-core", "a_view_ahead_on_the_present_one_wants_nothing_more"),
    ("children priced on their parent's volume",
     "crates/tuile-core/src/traversal.rs",
     "self.push(child, id, 0, finer, &props.bounding_volume);",
     "self.push(child, child, 0, finer, &scene.tree.properties(child).bounding_volume);",
     "tuile-core", "an_envelope_refines_its_own_way_one_level_past_the_present"),
    ("an envelope that chooses a refined tile stops",
     "crates/tuile-core/src/traversal.rs",
     "        mask & !chosen\n",
     "        mask\n",
     "tuile-core", "an_envelope_refines_its_own_way_one_level_past_the_present"),
    ("the union's cone spares the culled ground",
     "crates/tuile-core/src/traversal.rs",
     "if self.cone.is_some_and(|c| !c.meets(&props.bounding_volume)) {",
     "if self.cone.is_some_and(|c| !c.meets(&props.bounding_volume) && false) {",
     "tuile-core", "an_envelope_sees_past_the_present_field_and_the_union_spares_the_rest"),
    ("the union is checked first",
     "crates/tuile-core/src/traversal.rs",
     "if sse * d * self.gain.0 <= tau * (d - self.nearer(toward).1).max(SSE_NEAR_DEPTH) {",
     "if false {",
     "tuile-core", "the_union_is_checked_first"),
    ("a pose's wants are its own bit's",
     "crates/tuile-core/src/pose.rs",
     "let mut bits = t.envelopes & all;",
     "let mut bits = all;",
     "tuile-core", "a_pose_wants_the_tiles_of_its_own_bit_at_their_chance"),
    ("a tile of no chance is not listed",
     "crates/tuile-core/src/pose.rs",
     "            if q > 0 {\n                wants[k].push",
     "            if q < u16::MAX {\n                wants[k].push",
     "tuile-core", "a_pose_wants_the_tiles_of_its_own_bit_at_their_chance"),
    ("a chance is a volume's",
     "crates/tuile-core/src/pose.rs",
     "            priced.fill(None);\n",
     "",
     "tuile-core", "a_pose_wants_the_tiles_of_its_own_bit_at_their_chance"),
    ("the envelope's spread is the distribution's",
     "crates/tuile-camera/src/forecast.rs",
     "        bin.sd = bin.sd.min((hi - lo) * 0.5);",
     "        bin.sd = 0.5 * bin.sd.min((hi - lo) * 0.5);",
     "tuile-camera", "the_envelope_is_the_distribution_the_fan_cuts"),
    ("a horizon's weight is its survival",
     "crates/tuile-camera/src/predict.rs",
     "let weight_permille = permille(decay(tau, laplace));",
     "let weight_permille = permille(decay(tau, 2.0 * laplace));",
     "tuile-camera", "predict"),
    ("an envelope lists a chosen tile's children, not the tile",
     "crates/tuile-core/src/traversal.rs",
     "        for &child in children {\n            self.push(child, id, 0, finer, &props.bounding_volume);\n        }\n",
     "        self.push(id, id, 0, finer, &props.bounding_volume);\n        for &child in children {\n            self.push(child, id, 0, finer, &props.bounding_volume);\n        }\n",
     "tuile-core", "an_envelope_lists_a_tile_once_and_none_the_present_chooses"),
    ("the union is priced at the envelopes' lenses",
     "crates/tuile-core/src/traversal.rs",
     "        .fold((0.0f64, f64::INFINITY), |(hi, lo), g| (hi.max(g), lo.min(g)));",
     "        .fold((0.0f64, f64::INFINITY), |(hi, lo), g| (hi.max(g), lo.min(g)));\n    let gain = (1.0, 1.0f64.min(gain.1));",
     "tuile-core", "the_union_holds_a_narrower_lens"),
    ("the union is the cloud of the eyes",
     "crates/tuile-core/src/traversal.rs",
     "        (along - self.radius, along + self.radius)",
     "        (along, along)",
     "tuile-core", "the_union_holds_the_cloud_of_the_eyes"),
]


def main():
    rows = []
    failed = False
    for name, path, original, mutated, package, test in MUTATIONS:
        source = open(path).read()
        if source.count(original) != 1:
            rows.append((name, test, "the original is not found once"))
            failed = True
            continue
        open(path, "w").write(source.replace(original, mutated))
        try:
            run = subprocess.run(
                ["cargo", "test", "-p", package, "--lib", test],
                capture_output=True, text=True)
        finally:
            open(path, "w").write(source)
        log = run.stdout + run.stderr
        if "test result: FAILED" in log:
            verdict = "red"
        elif run.returncode != 0:
            verdict = "build failed (not a test failure)"
            failed = True
        else:
            verdict = "GREEN: the test does not see it"
            failed = True
        rows.append((name, test, verdict))
        print(f"{name}: {verdict}", flush=True)
    with open(sys.argv[1], "a") as summary:
        summary.write("## Mutations\n\n| mutation | test | result |\n|---|---|---|\n")
        for r in rows:
            summary.write("| " + " | ".join(r) + " |\n")
    sys.exit(1 if failed else 0)


main()
