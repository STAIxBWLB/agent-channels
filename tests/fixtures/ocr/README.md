# Frozen OCR references

Generate synthetic inputs with `xcrun swift make.swift DIR` in an empty directory.
The 1000 by 800 canvas uses 48-point Courier Bold. Each label has 11 cells
at 0.6 em. The left edge is 100 and the baselines are 200 and 600 below the top.
The scan reference uses capital ink height, the PDF reference a full line box.

Compare page, source, order and text exactly against the JSONL files. For each
of x, y, w and h independently, allow absolute error up to **0.025** of the
corresponding page dimension (25 horizontal or 20 vertical units). This allows
for the difference between ink, line metrics and detector padding. Coordinates
are fractions from the top left, with width and height measured right and down.
Vision confidence and candidates depend on the system model. Check their types
and range. Text layers have confidence 1 and no alternatives.

Page 1 of mixed.pdf equals page 1 of text.pdf. Page 2 is scan.png with the same
normalized boxes and text. The clip 1:0.5-1 of scan.png must match lower.png
pixel for pixel. With an inclusive confidence threshold of 1, expect both scan
lines as separate crops in top-to-bottom order and no text-layer crops.
