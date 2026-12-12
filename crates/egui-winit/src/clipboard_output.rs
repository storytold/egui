use core::num::NonZeroU32;
use std::io;

/// The regular clipboard output selected from an egui platform-output batch.
pub enum WindowsClipboardOutput<'a> {
    /// Text to publish.
    Text(&'a str),

    /// Image to publish.
    Image(&'a egui::ColorImage),
}

/// The Windows clipboard metadata captured by the publisher while the clipboard is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsClipboardPublication {
    /// Sequence number after writing the data.
    pub sequence: NonZeroU32,

    /// Native handle of the clipboard owner, if Windows reports an owner.
    pub owner: Option<usize>,

    /// The format identifiers that Windows reports for the publication.
    pub formats: Vec<u32>,
}

/// Publishes egui's selected regular clipboard output on the Windows event-loop thread.
pub trait WindowsClipboardPublisher: Send + Sync {
    /// Writes the selected output and obtains its metadata while the Windows clipboard is open.
    ///
    /// When a publisher is installed, egui makes one write attempt through that publisher.
    ///
    /// # Errors
    ///
    /// Return an error when the write fails or its metadata cannot be determined.
    fn publish(
        &self,
        window: &winit::window::Window,
        viewport: egui::ViewportId,
        output: WindowsClipboardOutput<'_>,
    ) -> io::Result<WindowsClipboardPublication>;

    /// Receives the result returned by [`Self::publish`] before the output batch finishes.
    fn publication_finished(
        &self,
        _viewport: egui::ViewportId,
        _result: io::Result<WindowsClipboardPublication>,
    ) {
    }
}

pub(crate) fn publish_or_default<T>(
    output: T,
    publisher: Option<impl FnOnce(&T) -> io::Result<WindowsClipboardPublication>>,
    default: impl FnOnce(T),
) -> Option<io::Result<WindowsClipboardPublication>> {
    if let Some(publish) = publisher {
        Some(publish(&output))
    } else {
        default(output);
        None
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use egui::epaint::mutex::Mutex;

    use super::*;

    #[test]
    fn a_later_copy_cannot_replace_the_publication_receipt() {
        let own = WindowsClipboardPublication {
            sequence: NonZeroU32::new(10).unwrap(),
            owner: Some(123),
            formats: vec![13],
        };
        let later = WindowsClipboardPublication {
            sequence: NonZeroU32::new(11).unwrap(),
            owner: Some(456),
            formats: vec![8],
        };
        let clipboard = Mutex::new(None);
        let reported = publish_or_default(
            String::from("selection"),
            Some(|text: &String| {
                assert_eq!(text, "selection");
                let mut opened = clipboard.lock();
                *opened = Some(own.clone());
                let receipt = opened.clone().unwrap();
                // A second writer runs after the publisher releases its clipboard guard.
                drop(opened);
                *clipboard.lock() = Some(later.clone());
                Ok(receipt)
            }),
            |_| {},
        );

        assert_eq!(reported.unwrap().unwrap(), own);
        assert_eq!(*clipboard.lock(), Some(later));
    }

    #[test]
    fn a_failed_publisher_never_calls_the_default_writer() {
        let attempts = Cell::new(0);
        let default_writes = Cell::new(0);
        let reported = publish_or_default(
            egui::ColorImage::filled([1, 1], egui::Color32::BLACK),
            Some(|_image: &egui::ColorImage| {
                attempts.set(attempts.get() + 1);
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            }),
            |_| default_writes.set(default_writes.get() + 1),
        );

        assert_eq!(attempts.get(), 1);
        assert_eq!(default_writes.get(), 0);
        assert_eq!(
            reported.unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn without_a_publisher_the_default_writer_receives_the_output() {
        let default_output = Cell::new(None);
        let result = publish_or_default(
            String::from("selection"),
            None::<fn(&String) -> io::Result<WindowsClipboardPublication>>,
            |text| default_output.set(Some(text)),
        );

        assert!(result.is_none());
        assert_eq!(default_output.into_inner().as_deref(), Some("selection"));
    }
}
