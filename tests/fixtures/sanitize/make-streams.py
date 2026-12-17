"""Build matched synthetic PDFs from pypdf.pdf with pikepdf 10.3.0."""
from io import BytesIO
from pathlib import Path
import re
import struct

import pikepdf

assert pikepdf.__version__ == "10.3.0"
assert pikepdf.__libqpdf_version__ == "12.2.0"
source = Path(__file__).with_name("pypdf.pdf")
for name, mode in [("modern", "generate"), ("classic", "disable")]:
    output = BytesIO()
    with pikepdf.open(source) as pdf:
        pdf.save(output, min_version="1.7", deterministic_id=True,
                 object_stream_mode=getattr(pikepdf.ObjectStreamMode, mode))
    data = output.getvalue()
    if name == "modern":
        assert b"/ObjStm" in data and b"/XRef" in data and b"/Predictor 12" in data
    Path(name + ".pdf").write_bytes(data)

# qpdf normalizes stream lengths. Move the last stream's length to a new
# integer after it, updating the classic table without changing page data.
body, table = data.split(b"\nxref\n")
body += b"\n"
length, = re.findall(rb"/Length (\d+) ", body)
body = body.replace(b"/Length " + length, b"/Length 6 0 R")
offset = len(body)
body += b"6 0 obj\n" + length + b"\nendobj\n"
assert table.startswith(b"0 6\n") and b"/Size 6 " in table
table = table.replace(b"0 6\n", b"0 7\n", 1).replace(b"/Size 6 ", b"/Size 7 ")
table = table.replace(b"trailer", f"{offset:010} 00000 n \ntrailer".encode())
table = re.sub(rb"startxref\n\d+", f"startxref\n{len(body)}".encode(), table)
Path("indirect.pdf").write_bytes(body + b"xref\n" + table)

# Add explicit alias records to qpdf's classic output, keeping
# physical offsets stable. Stripping redirects the resource reference
# (7 -> 9) and drops the entire Info branch (8 -> 2).
body, table = Path("classic.pdf").read_bytes().split(b"xref\n", 1)
assert body.count(b"/Resources << >>") == 1
body = body.replace(b"/Resources << >>", b"/Resources 7 0 R")
offsets = [int(v) for v in re.findall(rb"(\d{10}) 00000 n", table)]
assert len(offsets) == 5
offsets.append(len(body))
index = b"7 0 8 6 9 12\n"
# A named font makes resource lookup independently testable after stripping.
resources = b"<< /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>"
members = index + b"9 0 R\n2 0 R\n" + resources
body += (f"6 0 obj\n<< /Type /ObjStm /N 3 /First {len(index)} /Length {len(members)} >>\n"
         "stream\n").encode() + members + b"\nendstream\nendobj\n"
start = len(body)
records = [(0, 0, 65535)] + [(1, pos, 0) for pos in offsets]
records += [(2, 6, slot) for slot in range(3)] + [(1, start, 0)]
xref = b"".join(struct.pack(">BIH", *record) for record in records)
ids, = re.findall(rb"/ID (\[.*?\])", table)
body += (f"10 0 obj\n<< /Type /XRef /Size 11 /W [1 4 2] /Length {len(xref)} "
         "/Root 1 0 R /Info 8 0 R /ID ").encode() + ids + b" >>\nstream\n"
body += xref + f"\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n".encode()
Path("alias.pdf").write_bytes(body)

for name in ("modern", "classic", "indirect", "alias"):
    with pikepdf.open(name + ".pdf", attempt_recovery=False) as pdf:
        assert not pdf.check_pdf_syntax()
        assert pdf.pages[0].Contents.read_bytes() == b"0 0 20 20 re f"
