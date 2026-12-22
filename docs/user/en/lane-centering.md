# Camera offset

`CameraOffset` in `ej > Camera offset` (default 0 = off, -50–50 cm) adds curvature that shifts the car sideways in laneless mode. Positive moves right, negative moves left. It does not measure the vehicle position; it adds the fixed curvature for shifting by the set distance at the one-second lookahead point (5–30 m), i.e. lateral acceleration of twice the offset (about 0.6 m/s² for 30 cm). The 1.5 m/s² / 0.02 m⁻¹ caps and 0.01 m⁻¹/s slew limit apply.

It operates only when the left lane line is visible and either the right line is not, or no further-left line is visible (leftmost lane). Right-line-only is excluded because pushing right could approach the kerb. The condition must hold for one second to engage and be lost for two seconds to release. The 5–10 km/h fade-in and the lane-change two-second holdoff apply.

Physical driving performance has not been validated.
