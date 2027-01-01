# Repairs how the formatters of rustc show enums, after three bugs of LLDB (seen in lldb-1703).
#
# LLDB describes an enum with a struct per variant: `$variant$<number>` with the field `$discr$`,
# and `$variant$` for the variant that has no number of its own. The formatters compare the
# number with `$discr$`.
# - The number keeps only its low 32 bits, and for a 128-bit one it is always 16. So
#   `None::<String>`, 0x8000000000000000 or 0xffffffffffffffff in memory, matches no name and
#   shows as `Some` with garbage in it. And an empty `Some(Vec)` with the capacity 0 matches the
#   name that means 0x8000000000000000.
# - `$discr$` is at offset 0, whatever its real offset is. The real one ends up as the size of a
#   bit field. So `None::<Duration>` is read from the seconds.
# - A variant and a type of the same name and size count as one type: in
#   `enum Expr { Call(Call), .. }` the struct `Call` gets the fields of the variant, or the other
#   way round: the one that LLDB reads first wins. When the variant wins it contains itself, and
#   LLDB never answers again. So `harwex_read_types` makes LLDB read the structs first.
# A wrong value is worse than none: what cannot be known here is `<unknown variant>` or
# `<unknown value>`.
def _harwex_install():
    import sys

    import lldb

    providers = sys.modules.get("lldb_providers")
    lookup = sys.modules.get("lldb_lookup")
    needed = ("ClangEncodedEnumProvider", "ClangEncodedEnumSummaryProvider", "TupleSummaryProvider", "StructSummaryProvider")
    if not all(hasattr(providers, n) and hasattr(lookup, n) for n in needed[:2]) or not all(hasattr(providers, n) for n in needed):
        return

    UNKNOWN_VARIANT = "<unknown variant>"
    UNKNOWN_VALUE = "<unknown value>"
    PREFIX = "$variant$"

    # The types of core::num::niche_types with 64 and 128 bits, and the values they can have.
    NICHES = {
        "UsizeNoHighBit": lambda v: v < 1 << 63,
        "I64NotAllOnes": lambda v: v != (1 << 64) - 1,
        "U64NotAllOnes": lambda v: v != (1 << 64) - 1,
    }
    for name in ("Usize", "Isize", "U64", "I64", "U128", "I128"):
        NICHES["NonZero%sInner" % name] = lambda v: v != 0

    def offset_of(discr):
        return discr.GetOffsetInBytes() + discr.GetBitfieldSizeInBits()

    def field_named(kind, name):
        for field in kind.fields:
            if field.name == name:
                return field
        return None

    def validity(kind, offset, size, depth=0):
        """A test for the values that the field at `offset` of a type can have.

        The text "tag" stands for the tag of another enum, None for a field we do not know."""
        kind = kind.GetCanonicalType()
        if depth > 40:
            return None
        if kind.IsPointerType():
            return (lambda v: v != 0) if offset == 0 and kind.GetByteSize() == size else None
        name = kind.GetName() or ""
        if "::niche_types::" in name:
            return NICHES.get(name.rsplit("::", 1)[1]) if offset == 0 and kind.GetByteSize() == size else None
        if kind.GetTypeClass() == lldb.eTypeClassEnumeration:
            known = {m.GetValueAsUnsigned() for m in kind.GetEnumMembers()}
            return known.__contains__ if offset == 0 else None
        if kind.IsArrayType():
            item = kind.GetArrayElementType()
            step = item.GetByteSize()
            return validity(item, offset % step, size, depth + 1) if step else None
        fields = kind.fields
        if len(fields) == 1 and fields[0].name == "$variants$":
            variants = fields[0].GetType()
            default = field_named(variants, PREFIX)
            if default is None:
                discr = field_named(variants.fields[0].GetType(), "$discr$")
                return "tag" if discr is not None and offset_of(discr) == offset else None
            # The type of the variant itself, which starts where its enum does.
            return validity(field_named(default.GetType(), "value").GetType(), offset, size, depth + 1)
        for field in fields:
            start = field.GetOffsetInBytes()
            if start <= offset < start + field.GetType().GetByteSize():
                return validity(field.GetType(), offset - start, size, depth + 1)
        return None

    def number_at(valobj, offset, size):
        """Read as bytes, because LLDB gives no 128-bit numbers. Not through a child of the value:
        LLDB keeps one child per offset, and the variant can need the one at this offset."""
        error = lldb.SBError()
        data = valobj.GetData()
        raw = data.ReadRawData(error, offset, size) if size else None
        if not raw or error.Fail():
            return None
        return int.from_bytes(raw, "little" if data.GetByteOrder() == lldb.eByteOrderLittle else "big")

    def without_number(name, variants):
        """Several variants and no number: all but one cannot exist."""
        if len(variants) == 1:
            return variants[0]
        if name.startswith("core::result::Result<") and name.endswith((", !>", ", core::convert::Infallible>")):
            return variants[0]
        return None

    def current_variant(valobj):
        """The index and the field of the variant in memory, or None when nobody can tell."""
        name = valobj.GetTypeName() or ""
        variants = valobj.GetType().GetCanonicalType().fields[0].GetType().fields
        default, tagged, discr = [], [], None
        for variant in enumerate(variants):
            found = field_named(variant[1].GetType(), "$discr$")
            if found is None:
                default.append(variant)
            else:
                discr = discr or found
                tagged.append((variant[1].name[len(PREFIX):], variant))
        if not tagged:
            return without_number(name, default)
        if len(default) > 1:
            return None
        size, offset = discr.GetType().GetByteSize(), offset_of(discr)
        value = number_at(valobj, offset, size)
        if value is None:
            return None
        default = default[0] if default else None
        if size > 8:
            if default is None:
                # The names say nothing. The number of these two is their position.
                known = name.startswith(("core::option::Option<", "core::result::Result<"))
                return tagged[value][1] if known and len(tagged) == 2 and value < 2 else None
            matches = [v for _, v in tagged]
        else:
            mask = (1 << min(size * 8, 32)) - 1
            matches = [v for n, v in tagged if n.isdigit() and int(n) & mask == value & mask]
        if not matches:
            return default
        found = matches[0] if len(matches) == 1 else None
        if size <= 4 or default is None:
            return found
        # The low bits match. A value that the field itself can have belongs to the variant with
        # that field.
        valid = validity(field_named(default[1].GetType(), "value").GetType(), offset, size)
        if valid is None:
            return None
        if valid == "tag":
            # Tags are small, or small and negative.
            return found if value >> 32 in (0, 0xFFFFFFFF) else None
        return default if valid(value) else found

    # Variants like `Call(Call)`, as "Expr::Call" in the root of a crate and "ast::Expr::Call" in
    # a module. The sources tell, LLDB cannot.
    wrappers = set()

    def is_wrapper(base, variant):
        path = base.split("::")
        return "::".join(path[1:][-2:] + [variant]) in wrappers

    class EnumProvider:
        """The fields of the variant in memory are the children."""

        def __init__(self, valobj, internal_dict):
            self.valobj = valobj
            self.update()

        def update(self):
            self.name = UNKNOWN_VARIANT
            self.children = []
            found = current_variant(self.valobj)
            if found is None:
                return
            index, variant = found
            self.name = variant.GetType().GetName().rsplit("::", 1)[-1].removesuffix("$Variant")
            # By the index: the names of 128-bit numbers are equal.
            value = self.valobj.GetChildAtIndex(0).GetChildAtIndex(index).GetChildMemberWithName("value")
            owner = self.valobj.GetTypeName() or ""
            base = owner.split("<", 1)[0]
            if (value.GetTypeName() or "").startswith("%s::%s" % (owner, self.name)):
                for field in value.GetType().fields:
                    self.children.append((field.name, value.GetChildMemberWithName(field.name)))
                if not self.children and base in ("core::option::Option", "core::result::Result") and self.name != "None":
                    self.name += "(())"
            elif is_wrapper(base, self.name):
                # LLDB took the struct for the variant around it. Both have the same size, so the
                # struct fills the variant.
                self.children.append(("__0", value))
            else:
                self.name += "(%s)" % UNKNOWN_VALUE

        def has_children(self):
            return bool(self.children)

        def num_children(self):
            return len(self.children)

        def get_child_index(self, name):
            names = [shown_name(n) for n, _ in self.children]
            return names.index(name) if name in names else -1

        def get_child_at_index(self, index):
            if not 0 <= index < len(self.children):
                return None
            name, child = self.children[index]
            if shown_name(name) == name:
                return child
            address = child.GetLoadAddress()
            if address != lldb.LLDB_INVALID_ADDRESS:
                return child.CreateValueFromAddress(shown_name(name), address, child.GetType())
            return child.CreateValueFromData(shown_name(name), child.GetData(), child.GetType())

    def shown_name(name):
        return name[2:] if name.startswith("__") and name[2:].isdigit() else name

    def summarize(valobj, internal_dict):
        target = valobj.Dereference() if valobj.TypeIsPointerType() else valobj
        found = EnumProvider(target.GetNonSyntheticValue(), internal_dict)
        if not found.children:
            return found.name
        fields = target.GetSyntheticValue()
        if found.children[0][0].startswith("__"):
            return found.name + providers.TupleSummaryProvider(fields, internal_dict)
        return found.name + providers.StructSummaryProvider(fields, internal_dict)

    # LLDB finds a formatter by its name in this module.
    lookup.ClangEncodedEnumProvider = providers.ClangEncodedEnumProvider = EnumProvider
    lookup.ClangEncodedEnumSummaryProvider = summarize

    mixed_up = {}

    def is_mixed_up(kind, internal_dict):
        """A value whose type is the struct of a variant. Only the field `value` above has such a
        type, and it is never shown itself. So the value is of another type with that name."""
        while kind.IsPointerType():
            kind = kind.GetPointeeType()
        name = (kind.GetName() or "").split("<", 1)[0]
        parent, _, short = name.rpartition("::")
        # Most types are in a module, and modules are lower case.
        if not parent.rsplit("::", 1)[-1][:1].isupper():
            return False
        if name not in mixed_up:
            known = lldb.debugger.GetSelectedTarget().FindFirstType(parent)
            fields = known.fields if known.IsValid() else []
            variants = fields[0].GetType().fields if len(fields) == 1 and fields[0].name == "$variants$" else []
            mixed_up[name] = any(v.GetType().GetName().endswith("::%s$Variant" % short) for v in variants)
        return mixed_up[name]

    class NoChildren:
        def __init__(self, valobj, internal_dict):
            pass

        def num_children(self):
            return 0

        def get_child_index(self, name):
            return -1

        def get_child_at_index(self, index):
            return None

        def update(self):
            return False

        def has_children(self):
            return False

    def is_enum_pointer(kind, internal_dict):
        if not kind.IsPointerType():
            return False
        fields = kind.GetPointeeType().GetCanonicalType().fields
        return len(fields) == 1 and fields[0].name == "$variants$"

    class EnumPointerProvider(EnumProvider):
        """LLDB gives a pointer the raw children of an enum."""

        def __init__(self, valobj, internal_dict):
            super().__init__(valobj.Dereference().GetNonSyntheticValue(), internal_dict)

    def is_tuple_pointer(kind, internal_dict):
        if not kind.IsPointerType():
            return False
        fields = kind.GetPointeeType().GetCanonicalType().fields
        return len(fields) > 0 and fields[0].name == "__0"

    class TuplePointerProvider(NoChildren):
        """Rust 1.100 finds no fields behind a pointer to a tuple struct."""

        def __init__(self, valobj, internal_dict):
            self.target = valobj.Dereference().GetNonSyntheticValue()

        def num_children(self):
            return self.target.GetNumChildren()

        def get_child_index(self, name):
            return int(name) if name.isdigit() else -1

        def get_child_at_index(self, index):
            child = self.target.GetChildAtIndex(index)
            return child.Clone(str(index)) if child.IsValid() else None

        def has_children(self):
            return True

    def read_types(names, known_wrappers):
        target = lldb.debugger.GetSelectedTarget()
        for name in names:
            target.FindFirstType(name)
        wrappers.update(known_wrappers)

    lldb.harwex_read_types = read_types
    lookup.harwex_is_mixed_up = is_mixed_up
    lookup.harwex_is_enum_pointer = is_enum_pointer
    lookup.harwex_unknown_value = lambda valobj, internal_dict: UNKNOWN_VALUE
    lookup.HarwexNoChildren = NoChildren
    lookup.HarwexEnumPointer = EnumPointerProvider
    lookup.harwex_is_tuple_pointer = is_tuple_pointer
    lookup.HarwexTuplePointer = TuplePointerProvider
    category = lldb.debugger.CreateCategory("Harwex")

    def recognized_by(name):
        return lldb.SBTypeNameSpecifier("lldb_lookup." + name, lldb.eFormatterMatchCallback)

    # The formatters before Rust 1.100 follow a pointer themselves.
    if hasattr(lookup, "is_gnu_enum"):
        category.AddTypeSynthetic(recognized_by("harwex_is_enum_pointer"), lldb.SBTypeSynthetic.CreateWithClassName("lldb_lookup.HarwexEnumPointer"))
        category.AddTypeSynthetic(recognized_by("harwex_is_tuple_pointer"), lldb.SBTypeSynthetic.CreateWithClassName("lldb_lookup.HarwexTuplePointer"))
    # The last one wins.
    category.AddTypeSummary(recognized_by("harwex_is_mixed_up"), lldb.SBTypeSummary.CreateWithFunctionName("lldb_lookup.harwex_unknown_value"))
    category.AddTypeSynthetic(recognized_by("harwex_is_mixed_up"), lldb.SBTypeSynthetic.CreateWithClassName("lldb_lookup.HarwexNoChildren"))
    # Enabled last, so LLDB asks it before the formatters of rustc.
    category.SetEnabled(True)


_harwex_install()
