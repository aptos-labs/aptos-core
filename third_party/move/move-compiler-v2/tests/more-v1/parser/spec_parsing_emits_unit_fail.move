module 0x42::M {
    spec with_emits {
        emits _msg to ();
    }
    fun with_emits<T: drop>(_msg: T) {}
}
