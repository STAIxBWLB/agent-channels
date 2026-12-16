"""Regenerate in an empty directory with the listed Python packages."""
from datetime import datetime
from sys import argv

import docx
import openpyxl
import pptx
import xlsxwriter
from openpyxl.styles import Alignment, Border, Font, PatternFill, Protection, Side
from openpyxl.formatting.rule import CellIsRule
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from pptx.opc.constants import RELATIONSHIP_TYPE as RT
from pypdf import PdfWriter
from pypdf.generic import DecodedStreamObject, NameObject
from reportlab.pdfgen.canvas import Canvas

author = "PRIVATE_MARKER"
body = "Synthetic sample"
date = datetime(2020, 1, 1)

doc = docx.Document()
doc.core_properties.author = author
doc.add_heading("Quarterly sample", 1)
doc.add_paragraph(body, style="List Bullet")
doc.sections[0].header.paragraphs[0].text = "Sample header"
doc.sections[0].footer.paragraphs[0].text = "Sample footer"
table = doc.add_table(2, 2)
table.style = "Table Grid"
table.cell(0, 0).text = "Total"
table.cell(1, 0).text = "42"
doc.save("default.docx")
# Omit the template's padded thumbnail before saving.
for relation in list(doc.part.package.rels.values()):
    if relation.reltype == RT.THUMBNAIL:
        del doc.part.package.rels[relation.rId]
doc.save("python-docx.docx")

deck = pptx.Presentation()
deck.core_properties.author = author
deck.core_properties.last_modified_by = author
slide = deck.slides.add_slide(deck.slide_layouts[5])
slide.shapes.title.text = body
slide.shapes.add_table(2, 2, 100000, 1800000, 2800000, 1300000).table.cell(0, 0).text = "Total"
slide.notes_slide.notes_text_frame.text = "Slide notes"
outline = slide.shapes.build_freeform(0, 0)
outline.add_line_segments([(500000, 0), (250000, 300000)], close=True)
outline.convert_to_shape(4000000, 1800000)
deck.save("default.pptx")
# Start without the default template's opaque printer settings.
for relation in list(deck.part.rels.values()):
    if relation.reltype == RT.PRINTER_SETTINGS:
        deck.part.drop_rel(relation.rId)
# The stock preview carries EXIF. Save this presentation without it.
package = deck.part.package
for relation in list(package._rels.values()):
    if relation.reltype == RT.THUMBNAIL:
        package.drop_rel(relation.rId)
deck.save("python-pptx.pptx")

book = openpyxl.Workbook()
book.properties.creator = author
sheet = book.active
sheet["A1"] = body
cell = sheet["A2"]
cell.value = 42500
cell.font = Font(bold=True, italic=True, underline="single")
cell.fill = PatternFill("solid", fgColor="FFFF00")
edge = Side(style="thin", color="000000")
cell.border = Border(left=edge, right=edge, top=edge, bottom=edge)
cell.number_format = '#,##0.000'
cell.alignment = Alignment(horizontal="center", vertical="top", wrap_text=True)
cell.protection = Protection(locked=False)
sheet.conditional_formatting.add("A2", CellIsRule(operator="greaterThan", formula=["100"], font=Font(bold=True)))
chart = openpyxl.chart.BarChart()
chart.add_data(openpyxl.chart.Reference(sheet, min_col=1, min_row=2, max_row=2))
sheet.add_chart(chart, "C3")
book.save("openpyxl.xlsx")

with xlsxwriter.Workbook("xlsxwriter.xlsx") as book:
    book.set_properties({"author": author, "created": date})
    sheet = book.add_worksheet()
    sheet.write(0, 0, body)
    style = book.add_format({"bold": True, "border": 1, "bg_color": "#FFFF00",
                             "num_format": "#,##0.000", "align": "center"})
    sheet.write(1, 0, 42500, style)

canvas = Canvas("reportlab.pdf", invariant=True)
canvas.setAuthor(author)
pdfmetrics.registerFont(TTFont("Heading", argv[1]))
canvas.setFont("Heading", 14)
canvas.drawString(36, 70, "합성 문서")
canvas.setFont("Helvetica", 11)
canvas.drawString(36, 36, body)
canvas.save()

writer = PdfWriter()
page = writer.add_blank_page(width=300, height=300)
stream = DecodedStreamObject()
stream.set_data(b"0 0 20 20 re f")
page[NameObject("/Contents")] = writer._add_object(stream)
writer.add_metadata({"/Author": author})
writer.write("pypdf.pdf")
