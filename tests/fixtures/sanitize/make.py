"""Regenerate in an empty directory with the listed Python packages."""
from datetime import datetime

import docx
import openpyxl
import pptx
import xlsxwriter
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pypdf import PdfWriter
from pypdf.generic import DecodedStreamObject, NameObject
from reportlab.pdfgen.canvas import Canvas

author = "PRIVATE_MARKER"
body = "Synthetic sample"
date = datetime(2020, 1, 1)

doc = docx.Document()
# Omit the template's padded thumbnail before saving.
for relation in list(doc.part.package.rels.values()):
    if relation.reltype == RT.THUMBNAIL:
        del doc.part.package.rels[relation.rId]
doc.core_properties.author = author
doc.add_paragraph(body)
doc.save("python-docx.docx")

deck = pptx.Presentation()
# Start without the default template's opaque printer settings.
for relation in list(deck.part.rels.values()):
    if relation.reltype == RT.PRINTER_SETTINGS:
        deck.part.drop_rel(relation.rId)
# The stock preview carries EXIF. Save this presentation without it.
package = deck.part.package
for relation in list(package._rels.values()):
    if relation.reltype == RT.THUMBNAIL:
        package.drop_rel(relation.rId)
deck.core_properties.author = author
deck.core_properties.last_modified_by = author
slide = deck.slides.add_slide(deck.slide_layouts[5])
slide.shapes.title.text = body
deck.save("python-pptx.pptx")

book = openpyxl.Workbook()
book.security = None
book.properties.creator = author
book.active["A1"] = body
book.save("openpyxl.xlsx")

with xlsxwriter.Workbook("xlsxwriter.xlsx") as book:
    book.set_properties({"author": author, "created": date})
    book.add_worksheet().write(0, 0, body)

canvas = Canvas("reportlab.pdf", invariant=True)
canvas.setAuthor(author)
canvas.drawString(36, 36, body)
canvas.save()

writer = PdfWriter()
page = writer.add_blank_page(width=300, height=300)
stream = DecodedStreamObject()
stream.set_data(b"0 0 20 20 re f")
page[NameObject("/Contents")] = writer._add_object(stream)
writer.add_metadata({"/Author": author})
writer.write("pypdf.pdf")
