//! Native JVM constructors emission.
use super::*;

/// Creates a default constructor `<init>()V` that just calls `super()`.
pub(in crate::lower2) fn create_default_constructor(
    cp: &mut InternedConstantPool,
    super_class_index: u16,
) -> jvm::Result<jvm::Method> {
    let init_name_index = cp.add_utf8("<init>")?;
    let init_desc_index = cp.add_utf8("()V")?;

    // Add reference to super.<init>()V
    let super_init_ref_index = cp.add_method_ref(super_class_index, "<init>", "()V")?;

    let instructions = vec![
        Instruction::Aload_0,
        Instruction::Invokespecial(super_init_ref_index),
        Instruction::Return,
    ];

    let max_locals = 1;

    let code_attribute =
        code_attribute_for_descriptor(cp, max_locals, instructions, "()V", false, None, "<init>")?;

    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: init_name_index,
        descriptor_index: init_desc_index,
        attributes: vec![code_attribute],
    })
}

/// Creates a constructor for a class declared with `#[jvm::extends]`.
///
/// `spec` is a constructor descriptor, optionally followed by `:` and the
/// descriptor of the superclass constructor to call (default: the same one).
/// The superclass constructor receives the leading arguments; the remaining
/// ones initialise the struct's leading fields, in declaration order. Fields
/// without an argument keep the JVM default (null, zero or false).
pub(super) fn create_super_constructor(
    cp: &mut InternedConstantPool,
    this_class_index: u16,
    super_class_index: u16,
    fields: &[(String, Type)],
    spec: &str,
) -> jvm::Result<jvm::Method> {
    let (descriptor, super_descriptor) = spec.split_once(':').unwrap_or((spec, spec));
    let params = constructor_params(descriptor)?;
    let super_params = constructor_params(super_descriptor)?;
    if super_params.len() > params.len()
        || params.len() - super_params.len() > fields.len()
        || super_params
            .iter()
            .zip(&params)
            .any(|(a, b)| get_type_size(a) != get_type_size(b) || a.is_jvm_reference_type() != b.is_jvm_reference_type())
    {
        return Err(jvm::Error::VerificationError {
            context: "superclass constructor".into(),
            message: format!(
                "`{descriptor}` must start with the parameters of `{super_descriptor}` and have at most one more per field"
            ),
        });
    }
    let mut instructions = vec![Instruction::Aload_0];
    let mut local = 1u16;
    for ty in &super_params {
        instructions.push(get_load_instruction(ty, local)?);
        local += get_type_size(ty);
    }
    let max_locals = 1 + params.iter().map(get_type_size).sum::<u16>();
    let super_init = cp.add_method_ref(super_class_index, "<init>", super_descriptor)?;
    instructions.push(Instruction::Invokespecial(super_init));
    for (ty, (field_name, field_ty)) in params[super_params.len()..].iter().zip(fields) {
        let field =
            cp.add_field_ref(this_class_index, field_name, &field_ty.to_jvm_descriptor())?;
        instructions.push(Instruction::Aload_0);
        instructions.push(get_load_instruction(ty, local)?);
        instructions.push(Instruction::Putfield(field));
        local += get_type_size(ty);
    }
    instructions.push(Instruction::Return);
    let code = code_attribute_for_descriptor(
        cp,
        max_locals,
        instructions,
        descriptor,
        false,
        None,
        "<init>",
    )?;
    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: cp.add_utf8("<init>")?,
        descriptor_index: cp.add_utf8(descriptor)?,
        attributes: vec![code],
    })
}

/// Creates `super$name`, a public method that calls the superclass
/// implementation of `name` (`invokespecial`), for `#[jvm::extends]` classes
/// whose overrides need to defer to the method they replace.
///
/// `spec` is `name(args)ret`, the method's name followed by its descriptor.
pub(super) fn create_super_accessor(
    cp: &mut InternedConstantPool,
    super_class_index: u16,
    spec: &str,
) -> jvm::Result<jvm::Method> {
    let invalid = || jvm::Error::VerificationError {
        context: "superclass method".into(),
        message: format!("expected `name(args)ret`, found `{spec}`"),
    };
    let open = spec.find('(').filter(|open| *open > 0).ok_or_else(invalid)?;
    let (name, descriptor) = spec.split_at(open);
    let close = descriptor.rfind(')').ok_or_else(invalid)?;
    let params = descriptor_types(&descriptor[1..close]).ok_or_else(invalid)?;
    let ret = &descriptor[close + 1..];
    let ret = if ret == "V" {
        Type::Void
    } else {
        match descriptor_types(ret).ok_or_else(invalid)?.as_slice() {
            [ty] => ty.clone(),
            _ => return Err(invalid()),
        }
    };
    let mut instructions = vec![Instruction::Aload_0];
    let mut local = 1u16;
    for ty in &params {
        instructions.push(get_load_instruction(ty, local)?);
        local += get_type_size(ty);
    }
    let method = cp.add_method_ref(super_class_index, name, descriptor)?;
    instructions.push(Instruction::Invokespecial(method));
    instructions.push(return_instruction_for_type(&ret));
    let accessor = format!("super${name}");
    let code =
        code_attribute_for_descriptor(cp, local, instructions, descriptor, false, None, &accessor)?;
    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: cp.add_utf8(&accessor)?,
        descriptor_index: cp.add_utf8(descriptor)?,
        attributes: vec![code],
    })
}

/// The parameter types of a `(...)V` descriptor, reduced to their JVM local kinds.
fn constructor_params(descriptor: &str) -> jvm::Result<Vec<Type>> {
    descriptor
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(")V"))
        .and_then(descriptor_types)
        .ok_or_else(|| jvm::Error::VerificationError {
            context: "superclass constructor".into(),
            message: format!("invalid constructor descriptor `{descriptor}`"),
        })
}

/// A sequence of field descriptors, reduced to their JVM local kinds.
fn descriptor_types(descriptors: &str) -> Option<Vec<Type>> {
    let invalid = || ();
    let parse = || -> Result<Vec<Type>, ()> {
    let mut types = Vec::new();
    let mut chars = descriptors.chars();
    while let Some(c) = chars.next() {
        types.push(match c {
            'Z' | 'B' | 'C' | 'S' | 'I' => Type::I32,
            'J' => Type::I64,
            'F' => Type::F32,
            'D' => Type::F64,
            'L' | '[' => {
                let mut c = c;
                while c == '[' {
                    c = chars.next().ok_or_else(invalid)?;
                }
                if c == 'L' {
                    chars.by_ref().find(|c| *c == ';').ok_or_else(invalid)?;
                }
                Type::Class("java/lang/Object".into())
            }
            _ => return Err(invalid()),
        });
    }
    Ok(types)
    };
    parse().ok()
}

pub(super) fn create_field_constructor(
    cp: &mut InternedConstantPool,
    this_class_index: u16,
    super_class_index: u16,
    fields: &[(String, Type)],
) -> jvm::Result<jvm::Method> {
    let init_name_index = cp.add_utf8("<init>")?;
    let descriptor = format!(
        "({})V",
        fields
            .iter()
            .filter(|(_, ty)| ty.has_jvm_value())
            .map(|(_, ty)| ty.to_jvm_descriptor())
            .collect::<String>()
    );
    let init_desc_index = cp.add_utf8(&descriptor)?;
    let super_init_ref_index = cp.add_method_ref(super_class_index, "<init>", "()V")?;

    let mut instructions = vec![
        Instruction::Aload_0,
        Instruction::Invokespecial(super_init_ref_index),
    ];
    let mut next_local = 1;

    for (field_name, field_ty) in fields.iter().filter(|(_, ty)| ty.has_jvm_value()) {
        let field_ref =
            cp.add_field_ref(this_class_index, field_name, &field_ty.to_jvm_descriptor())?;
        instructions.push(Instruction::Aload_0);
        instructions.push(get_load_instruction(field_ty, next_local)?);
        instructions.push(Instruction::Putfield(field_ref));

        let field_size = get_type_size(field_ty);

        next_local += field_size;
    }

    instructions.push(Instruction::Return);

    let mut parameters = Vec::new();
    for (field_name, _) in fields.iter().filter(|(_, ty)| ty.has_jvm_value()) {
        let name_index = cp.add_utf8(field_name)?;
        parameters.push(jvm::attributes::MethodParameter {
            name_index,
            access_flags: MethodAccessFlags::empty(),
        });
    }
    let method_parameters_attribute_name_index = cp.add_utf8("MethodParameters")?;

    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: init_name_index,
        descriptor_index: init_desc_index,
        attributes: vec![
            code_attribute_for_descriptor(
                cp,
                next_local,
                instructions,
                &descriptor,
                false,
                None,
                "<init>",
            )?,
            Attribute::MethodParameters {
                name_index: method_parameters_attribute_name_index,
                parameters,
            },
        ],
    })
}

pub(super) fn create_relative_pointer_field_constructor(
    cp: &mut InternedConstantPool,
    this_class_index: u16,
    super_class_index: u16,
    fields: &[(String, Type)],
) -> jvm::Result<jvm::Method> {
    let descriptor = format!(
        "({})V",
        fields
            .iter()
            .map(|(_, ty)| {
                if matches!(ty, Type::Pointer(_)) {
                    format!("{}JJ", ty.to_jvm_descriptor())
                } else {
                    ty.to_jvm_descriptor()
                }
            })
            .collect::<String>()
    );
    let super_init = cp.add_method_ref(super_class_index, "<init>", "()V")?;
    let mut instructions = vec![Instruction::Aload_0, Instruction::Invokespecial(super_init)];
    let mut next_local = 1u16;
    let mut parameters = Vec::new();

    for (field_name, field_ty) in fields {
        let field =
            cp.add_field_ref(this_class_index, field_name, &field_ty.to_jvm_descriptor())?;
        instructions.push(Instruction::Aload_0);
        instructions.push(get_load_instruction(field_ty, next_local)?);
        instructions.push(Instruction::Putfield(field));
        parameters.push(jvm::attributes::MethodParameter {
            name_index: cp.add_utf8(field_name)?,
            access_flags: MethodAccessFlags::empty(),
        });
        next_local += get_type_size(field_ty);

        if matches!(field_ty, Type::Pointer(_)) {
            for offset_name in [
                oomir::relative_pointer_element_offset_field(field_name),
                oomir::relative_pointer_byte_offset_field(field_name),
            ] {
                let offset = cp.add_field_ref(this_class_index, &offset_name, "J")?;
                instructions.push(Instruction::Aload_0);
                instructions.push(get_load_instruction(&Type::I64, next_local)?);
                instructions.push(Instruction::Putfield(offset));
                parameters.push(jvm::attributes::MethodParameter {
                    name_index: cp.add_utf8(offset_name)?,
                    access_flags: MethodAccessFlags::SYNTHETIC,
                });
                next_local += 2;
            }
        }
    }
    instructions.push(Instruction::Return);

    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNTHETIC,
        name_index: cp.add_utf8("<init>")?,
        descriptor_index: cp.add_utf8(&descriptor)?,
        attributes: vec![
            code_attribute_for_descriptor(
                cp,
                next_local,
                instructions,
                &descriptor,
                false,
                None,
                "<init>",
            )?,
            Attribute::MethodParameters {
                name_index: cp.add_utf8("MethodParameters")?,
                parameters,
            },
        ],
    })
}

pub(super) fn create_managed_copy_method(
    cp: &mut InternedConstantPool,
    this_class_index: u16,
    class_name: &str,
    fields: &[(String, Type)],
) -> jvm::Result<jvm::Method> {
    let descriptor = "()Ljava/lang/Object;";
    let constructor_descriptor = format!(
        "({})V",
        fields
            .iter()
            .map(|(_, ty)| ty.to_jvm_descriptor())
            .collect::<String>()
    );
    let constructor = cp.add_method_ref(this_class_index, "<init>", &constructor_descriptor)?;
    let pointer_class = cp.add_class(oomir::POINTER_CLASS)?;
    let copy_managed_value = cp.add_method_ref(
        pointer_class,
        "copyManagedValue",
        "(Ljava/lang/Object;)Ljava/lang/Object;",
    )?;
    let object_type = Type::Class("java/lang/Object".to_string());
    let mut instructions = vec![Instruction::New(this_class_index), Instruction::Dup];

    for (field_name, field_ty) in fields {
        let field =
            cp.add_field_ref(this_class_index, field_name, &field_ty.to_jvm_descriptor())?;
        instructions.push(Instruction::Aload_0);
        instructions.push(Instruction::Getfield(field));
        if matches!(field_ty, Type::Pointer(_)) {
            for offset_name in [
                oomir::relative_pointer_element_offset_field(field_name),
                oomir::relative_pointer_byte_offset_field(field_name),
            ] {
                let offset = cp.add_field_ref(this_class_index, offset_name, "J")?;
                instructions.push(Instruction::Aload_0);
                instructions.push(Instruction::Getfield(offset));
            }
            let materialize = cp.add_method_ref(
                pointer_class,
                "materializeRelative",
                &format!("(L{};JJ)L{};", oomir::POINTER_CLASS, oomir::POINTER_CLASS),
            )?;
            instructions.push(Instruction::Invokestatic(materialize));
        } else if field_ty.is_jvm_reference_type() {
            instructions.push(Instruction::Invokestatic(copy_managed_value));
            instructions.extend(get_cast_instructions(
                "rustCopy",
                &object_type,
                field_ty,
                cp,
            )?);
        }
    }
    instructions.push(Instruction::Invokespecial(constructor));
    instructions.push(Instruction::Areturn);

    Ok(jvm::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
        name_index: cp.add_utf8("rustCopy")?,
        descriptor_index: cp.add_utf8(descriptor)?,
        attributes: vec![code_attribute_for_descriptor(
            cp,
            1,
            instructions,
            descriptor,
            false,
            Some(class_name),
            "rustCopy",
        )?],
    })
}
