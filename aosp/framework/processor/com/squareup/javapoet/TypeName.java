package com.squareup.javapoet;

import javax.lang.model.element.TypeElement;
import javax.lang.model.type.DeclaredType;
import javax.lang.model.type.TypeKind;
import javax.lang.model.type.TypeMirror;

/**
 * Build tool only: the name of a type without its annotations, which is what
 * AppSearch's safeparcel annotation processor takes JavaPoet's TypeName for.
 * A type that does not exist yet (a creator about to be generated) has its
 * simple name.
 */
public final class TypeName {
    private final String mName;

    private TypeName(String name) {
        mName = name;
    }

    public static TypeName get(TypeMirror type) {
        return new TypeName(name(type));
    }

    private static String name(TypeMirror type) {
        if (type.getKind() != TypeKind.DECLARED && type.getKind() != TypeKind.ERROR) {
            return type.toString();
        }
        DeclaredType declared = (DeclaredType) type;
        StringBuilder out = new StringBuilder(type.getKind() == TypeKind.ERROR
                ? declared.asElement().getSimpleName()
                : ((TypeElement) declared.asElement()).getQualifiedName());
        String separator = "<";
        for (TypeMirror arg : declared.getTypeArguments()) {
            out.append(separator).append(name(arg));
            separator = ", ";
        }
        return out.append(separator.equals("<") ? "" : ">").toString();
    }

    @Override
    public String toString() {
        return mName;
    }
}
