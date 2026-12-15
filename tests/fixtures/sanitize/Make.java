// Run with Apache POI 5.4.1 and its dependencies on the classpath.
import java.io.FileOutputStream;
import org.apache.poi.wp.usermodel.HeaderFooterType;
import org.apache.poi.xwpf.usermodel.XWPFDocument;
import org.apache.poi.xslf.usermodel.XMLSlideShow;

class Make {
    public static void main(String[] args) throws Exception {
        try (var doc = new XWPFDocument(); var out = new FileOutputStream("poi.docx")) {
            doc.getProperties().getCoreProperties().setCreator("PRIVATE_MARKER");
            var title = doc.createParagraph();
            title.setStyle("Heading1");
            title.createRun().setText("Synthetic sample");
            doc.createHeader(HeaderFooterType.DEFAULT).createParagraph().createRun().setText("Header");
            doc.createFooter(HeaderFooterType.DEFAULT).createParagraph().createRun().setText("Footer");
            doc.createTable(2, 2).getRow(0).getCell(0).setText("Total");
            doc.write(out);
        }
        try (var slides = new XMLSlideShow(); var out = new FileOutputStream("poi.pptx")) {
            slides.getProperties().getCoreProperties().setCreator("PRIVATE_MARKER");
            slides.getProperties().getCoreProperties().setLastModifiedByUser("PRIVATE_MARKER");
            var slide = slides.createSlide();
            slide.createTextBox().setText("Synthetic sample");
            slide.createTable(2, 2).getCell(0, 0).setText("Total");
            try (var original = new FileOutputStream("default-poi.pptx")) {
                slides.write(original);
            }
            // Also exercise a template without the padded thumbnail.
            var pkg = slides.getPackage();
            var thumbnail = pkg.getRelationshipsByType(
                "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"
            ).getRelationship(0);
            pkg.removePart(pkg.getPart(thumbnail));
            pkg.removeRelationship(thumbnail.getId());
            slides.write(out);
        }
    }
}
