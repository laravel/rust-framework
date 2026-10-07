// outerHTML retains its OOB element. Unwrap only with_oob's transport wrapper,
// mutating the fragment in place because htmx keeps its original reference.
document.addEventListener("htmx:oobBeforeSwap", (event) => {
    const fragment = event.detail.fragment;
    const wrapper = fragment.firstElementChild;
    if (wrapper?.hasAttribute("data-laravel-oob")) {
        fragment.replaceChildren(...wrapper.childNodes);
    }
});
