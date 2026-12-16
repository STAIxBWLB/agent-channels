"""Build matched synthetic PDFs from pypdf.pdf with pikepdf 10.3.0."""
from io import BytesIO
from pathlib import Path
import re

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
for name in ("modern", "classic", "indirect"):
    with pikepdf.open(name + ".pdf", attempt_recovery=False) as pdf:
        assert not pdf.check_pdf_syntax()
        assert pdf.pages[0].Contents.read_bytes() == b"0 0 20 20 re f"
