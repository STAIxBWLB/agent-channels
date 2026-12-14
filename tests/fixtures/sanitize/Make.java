// Run with Apache POI 5.4.1 and its dependencies on the classpath.
import java.io.FileOutputStream;
import org.apache.poi.xwpf.usermodel.XWPFDocument;
import org.apache.poi.xslf.usermodel.XMLSlideShow;

class Make {
    public static void main(String[] args) throws Exception {
        try (var doc = new XWPFDocument(); var out = new FileOutputStream("poi.docx")) {
            doc.getProperties().getCoreProperties().setCreator("PRIVATE_MARKER");
            doc.createParagraph().createRun().setText("Synthetic sample");
            doc.write(out);
        }
        try (var slides = new XMLSlideShow(); var out = new FileOutputStream("poi.pptx")) {
            slides.getProperties().getCoreProperties().setCreator("PRIVATE_MARKER");
            slides.getProperties().getCoreProperties().setLastModifiedByUser("PRIVATE_MARKER");
            // Omit the template's padded thumbnail before saving.
            var pkg = slides.getPackage();
            var thumbnail = pkg.getRelationshipsByType(
                "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"
            ).getRelationship(0);
            pkg.removePart(pkg.getPart(thumbnail));
            pkg.removeRelationship(thumbnail.getId());
            slides.createSlide().createTextBox().setText("Synthetic sample");
            slides.write(out);
        }
    }
}
